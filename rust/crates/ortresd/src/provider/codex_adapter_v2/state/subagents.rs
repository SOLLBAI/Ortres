//! The agents Codex starts by itself. Each has a native thread of its own, shown as a child of the
//! thread whose turn started it.

use std::collections::HashSet;
use std::sync::Arc;

use ortres_orchestration::model_switch::{ModelSelection, model_selections_equal};
use ortres_provider::adapter_event::{
    AppThreadCreated, MessageUpdated, ProviderAdapterV2Event, ProviderThreadUpdated,
    SubagentUpdated,
};
use ortres_provider::codex_items::{
    CodexSubagentText, codex_native_item_ref, codex_native_subagent_detail,
    codex_native_subagent_label, codex_user_message_text, trim_text,
};
use ortres_provider::provider_core::server_id_allocator::derive;
use ortres_provider::provider_core::server_provider_continuation_requests::{
    ContinuationDelivery, ProviderContinuationRequest,
};
use ortres_provider::provider_core::server_subagent_projection::{
    ConversationRole, MakeSubagentChildThreadInput, MakeSubagentConversationArtifactsInput,
    SubagentThreadTitleInput, make_subagent_child_thread, make_subagent_conversation_artifacts,
    subagent_thread_title,
};
use ortres_provider::provider_options::{OptionValue, ProviderOptionSelection};
use ortres_provider::server_notification::{
    BackgroundWorkReport, NotificationOutcome, background_work_notification,
};
use ortres_shared::orchestration_timing::is_orchestration_v2_work_active;
use serde_json::{Value, json};

use super::super::params::native_ref;
use super::super::{CODEX_PROVIDER, now_iso, timestamp_from_ms};
use super::turns::TurnContext;
use super::{ActiveTurn, Chore, State, node_updated, text_of, turn_item_updated};

/// `CodexSubagentThreadContext`.
pub(super) struct Subagent {
    /// The turn that uses the child: the one that started it, or a later one of the same thread.
    pub parent: Arc<TurnContext>,
    provider_thread: Value,
    child_thread: Value,
    child_root_node_id: String,
    child_thread_id: String,
    native_turn_ids: HashSet<String>,
    started_at: String,
    turn_item_id: String,
    turn_item_ordinal: u64,
    pub task: Value,
}

/// An entry of `subagentSelections`: what Codex said a thread runs with.
#[derive(Clone)]
pub(super) struct ThreadSelection {
    pub model: String,
    options: Option<Vec<ProviderOptionSelection>>,
}

impl ThreadSelection {
    fn on_instance(&self, instance_id: &Value) -> Value {
        let mut selection = json!({ "instanceId": instance_id, "model": self.model });
        if let Some(options) = &self.options {
            selection["options"] = json!(options);
        }
        selection
    }
}

/// `PendingCodexSubagentTurnStarted`: a turn that began before its thread was known as a child.
pub(super) struct PendingChildTurn {
    native_turn_id: String,
    started_at: String,
}

/// The input of `emitSubagentTaskUpdate`.
#[derive(Default)]
struct TaskUpdate<'a> {
    status: &'a str,
    /// `Some(None)` clears the result.
    result: Option<Option<&'a str>>,
    completed_at: Option<&'a str>,
    started_at: Option<&'a str>,
    /// Only a new turn may reopen a task that ended.
    reopen: bool,
    progress: Option<&'a str>,
}

/// The input of `registerSubagentThread`.
struct NewChild<'a> {
    native_thread_id: &'a str,
    native_tool_call_id: &'a str,
    prompt: &'a str,
    title: Option<&'a str>,
    model: Option<&'a str>,
    reasoning_effort: Option<&'a Value>,
    ordinal: i64,
    emit_initial_prompt: bool,
}

fn is_work_active(task: &Value) -> bool {
    is_orchestration_v2_work_active(text_of(task, "status").unwrap_or_default())
}

fn same_selection(left: &Value, right: &Value) -> bool {
    let read = |selection: &Value| serde_json::from_value::<ModelSelection>(selection.clone()).ok();
    match (read(left), read(right)) {
        (Some(left), Some(right)) => model_selections_equal(&left, &right),
        _ => false,
    }
}

impl State {
    /// `parentContext`, and its parent's, up to the root turn.
    fn ancestors(&self, context: &TurnContext) -> Vec<Arc<TurnContext>> {
        let mut ancestors: Vec<Arc<TurnContext>> = Vec::new();
        let mut child = context.subagent.as_ref();
        while let Some(subagent) = child.and_then(|child| self.subagents.get(child)) {
            let parent = Arc::clone(&subagent.parent);
            child = subagent.parent.subagent.as_ref();
            ancestors.push(parent);
        }
        ancestors
    }

    /// `isDescendantCodexTurn`.
    pub(super) fn is_descendant(
        &self,
        candidate: &TurnContext,
        ancestor: &Arc<TurnContext>,
    ) -> bool {
        self.ancestors(candidate)
            .iter()
            .any(|parent| Arc::ptr_eq(parent, ancestor))
    }

    /// `approvalOwnerCodexTurn`: the root turn, and the node of its child that `context` is or
    /// belongs to.
    pub(super) fn approval_owner(
        &self,
        context: &Arc<TurnContext>,
    ) -> (Arc<TurnContext>, Option<String>) {
        let mut lineage = vec![Arc::clone(context)];
        lineage.extend(self.ancestors(context));
        let owner = lineage.last().unwrap_or(context);
        let node = lineage
            .iter()
            .rev()
            .nth(1)
            .and_then(|child| child.subagent.as_ref())
            .and_then(|child| self.subagents.get(child))
            .and_then(|subagent| text_of(&subagent.task, "id"));
        (Arc::clone(owner), node.map(str::to_owned))
    }

    /// `markSubagentUsage`: the turn's own usage leaves out what its children use.
    fn mark_subagent_usage(&mut self, context: &TurnContext) {
        if let Some(native_thread_id) = context.native_thread_id() {
            self.usage_by_thread
                .entry(native_thread_id.to_owned())
                .or_default()
                .accumulator(&context.native_turn_id)
                .has_subagents = true;
        }
    }

    /// `emitSubagentTaskUpdate`.
    fn update_task(&mut self, native_thread_id: &str, update: &TaskUpdate<'_>) {
        let Some(subagent) = self.subagents.get_mut(native_thread_id) else {
            return;
        };
        let settled = !is_work_active(&subagent.task);
        // Late snapshots must not reopen completed children; only new turns may.
        if settled && is_orchestration_v2_work_active(update.status) && !update.reopen {
            return;
        }
        let now = now_iso();
        let task = &mut subagent.task;
        if !settled || update.reopen {
            task["status"] = json!(update.status);
        }
        if update.reopen {
            if let Some(fields) = task.as_object_mut() {
                fields.shift_remove("progress");
            }
            task["runId"] = json!(subagent.parent.run_id);
            task["parentNodeId"] = json!(subagent.parent.node_id);
        }
        if is_work_active(task) {
            task["completedAt"] = Value::Null;
        } else if task["completedAt"].is_null() {
            task["completedAt"] = json!(update.completed_at.unwrap_or(&now));
        }
        if let Some(started_at) = update.started_at {
            task["startedAt"] = json!(started_at);
            subagent.started_at = started_at.to_owned();
        }
        if let Some(progress) = update.progress {
            task["progress"] = json!(progress);
        }
        if let Some(result) = update.result {
            task["result"] = json!(result);
        }
        task["updatedAt"] = json!(now);

        let mut turn_item = json!({
            "id": subagent.turn_item_id,
            "threadId": task["threadId"],
            "runId": task["runId"],
            "nodeId": task["id"],
            "providerThreadId": task["providerThreadId"],
            "providerTurnId": subagent.parent.provider_turn_id,
            "nativeItemRef": task["nativeTaskRef"],
            "parentItemId": null,
            "ordinal": subagent.turn_item_ordinal,
            "status": task["status"],
            "title": task["title"],
            "startedAt": task["startedAt"],
            "completedAt": task["completedAt"],
            "updatedAt": task["updatedAt"],
            "type": "subagent",
            "subagentId": task["id"],
            "origin": task["origin"],
            "driver": task["driver"],
            "providerInstanceId": task["providerInstanceId"],
            "childThreadId": task["childThreadId"],
            "prompt": task["prompt"],
            "result": task["result"],
        });
        if let Some(progress) = task.get("progress") {
            turn_item["progress"] = progress.clone();
        }
        let task = task.clone();
        self.emit_subagent(task);
        self.emit(turn_item_updated(turn_item));
    }

    fn emit_subagent(&self, subagent: Value) {
        self.emit(ProviderAdapterV2Event::SubagentUpdated(SubagentUpdated {
            driver: CODEX_PROVIDER.to_owned(),
            subagent,
        }));
    }

    fn emit_provider_thread(&self, provider_thread: Value) {
        self.emit(ProviderAdapterV2Event::ProviderThreadUpdated(
            ProviderThreadUpdated {
                driver: CODEX_PROVIDER.to_owned(),
                provider_thread,
                pending_background_work: None,
                session_scoped: None,
                retained_native_turn_ids: None,
            },
        ));
    }

    /// `reportSubagentProgress`: a child's running item is the line its parent's row shows.
    pub(super) fn report_progress(&mut self, context: &TurnContext, progress: Option<&str>) {
        let (Some(child), Some(line)) = (&context.subagent, trim_text(progress)) else {
            return;
        };
        let Some(subagent) = self.subagents.get(child) else {
            return;
        };
        if !is_work_active(&subagent.task) || subagent.task["progress"] == line.as_str() {
            return;
        }
        let status = text_of(&subagent.task, "status")
            .unwrap_or_default()
            .to_owned();
        self.update_task(
            child,
            &TaskUpdate {
                status: &status,
                progress: Some(&line),
                ..TaskUpdate::default()
            },
        );
    }

    /// A child's final answer is its result.
    pub(super) fn set_child_result(&mut self, context: &TurnContext, text: &str) {
        let Some(child) = &context.subagent else {
            return;
        };
        let status = self
            .subagents
            .get(child)
            .and_then(|subagent| text_of(&subagent.task, "status"))
            .unwrap_or_default()
            .to_owned();
        self.update_task(
            child,
            &TaskUpdate {
                status: &status,
                result: Some(Some(text)),
                ..TaskUpdate::default()
            },
        );
    }

    /// `rememberSubagentTurnStarted`.
    pub(super) fn child_turn_started(
        &mut self,
        native_thread_id: &str,
        native_turn_id: &str,
        started_at: String,
    ) {
        let turn = PendingChildTurn {
            native_turn_id: native_turn_id.to_owned(),
            started_at,
        };
        if self.subagents.contains_key(native_thread_id) {
            self.start_child_turn(native_thread_id, &turn);
        } else {
            self.pending_child_turns
                .entry(native_thread_id.to_owned())
                .or_default()
                .push(turn);
        }
    }

    /// `emitSubagentProviderTurnStarted`.
    fn start_child_turn(&mut self, native_thread_id: &str, turn: &PendingChildTurn) {
        let native_turn_id = &turn.native_turn_id;
        let Some(subagent) = self.subagents.get(native_thread_id) else {
            return;
        };
        if subagent.native_turn_ids.contains(native_turn_id) {
            return;
        }
        let parent = subagent
            .parent
            .native_thread_id()
            .and_then(|id| self.active_turn_of(id))
            .and_then(|id| self.turns.active.get(&id))
            .map_or_else(
                || Arc::clone(&subagent.parent),
                |turn| Arc::clone(&turn.context),
            );
        let stopped = std::iter::once(Arc::clone(&parent))
            .chain(self.ancestors(&parent))
            .any(|ancestor| {
                self.terminalized_non_completed
                    .contains(&ancestor.native_turn_id)
            });
        let Some(subagent) = self.subagents.get_mut(native_thread_id) else {
            return;
        };
        subagent.native_turn_ids.insert(native_turn_id.clone());
        subagent.parent = Arc::clone(&parent);
        if stopped {
            self.chore(Chore::InterruptLateChild {
                native_thread_id: native_thread_id.to_owned(),
                native_turn_id: native_turn_id.clone(),
            });
            return;
        }
        let ordinal = self
            .last_turn_ordinals
            .entry(native_thread_id.to_owned())
            .and_modify(|ordinal| *ordinal += 1)
            .or_insert(1);
        let ordinal = *ordinal;
        let node_id = if ordinal == 1 {
            subagent.child_root_node_id.clone()
        } else {
            derive::node_from_provider_item(
                CODEX_PROVIDER,
                &format!("{native_turn_id}:thread-root"),
            )
        };
        let mut context = TurnContext::of_root(
            Arc::clone(&parent.input),
            native_turn_id,
            turn.started_at.clone(),
            false,
            None,
        );
        context.app_thread = subagent.child_thread.clone();
        context.thread_id = subagent.child_thread_id.clone();
        context.run_id = None;
        context.provider_thread = subagent.provider_thread.clone();
        context.ordinal = ordinal;
        context.node_id = node_id;
        context.subagent = Some(native_thread_id.to_owned());
        let context = Arc::new(context);
        let native_task_ref = subagent.task["nativeTaskRef"].clone();

        self.begin_turn(&context);
        self.turns.active.insert(
            native_turn_id.clone(),
            ActiveTurn::new(Arc::clone(&context)),
        );
        self.update_task(
            native_thread_id,
            &TaskUpdate {
                status: "running",
                started_at: Some(&turn.started_at),
                reopen: ordinal > 1,
                result: (ordinal > 1).then_some(None),
                ..TaskUpdate::default()
            },
        );
        let mut provider_thread = context.provider_thread.clone();
        provider_thread["status"] = json!("active");
        provider_thread["updatedAt"] = json!(now_iso());
        self.emit_provider_thread(provider_thread);
        self.emit(context.updated(context.record("running", None)));
        self.emit_child_root(&context, native_task_ref, "running", None);
    }

    /// The node of a child's turn.
    fn emit_child_root(
        &self,
        context: &TurnContext,
        native_task_ref: Value,
        status: &str,
        completed_at: Option<&str>,
    ) {
        self.emit(node_updated(json!({
            "id": context.node_id,
            "threadId": context.thread_id,
            "runId": null,
            "parentNodeId": null,
            "rootNodeId": context.node_id,
            "kind": "root_turn",
            "status": status,
            "countsForRun": false,
            "providerThreadId": context.provider_thread["id"],
            "providerTurnId": context.provider_turn_id,
            "nativeItemRef": native_task_ref,
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": context.started_at,
            "completedAt": completed_at,
        })));
    }

    /// What `finalizeCodexTurn` does for the turn of a child.
    pub(super) fn settle_child_turn(
        &mut self,
        context: &TurnContext,
        status: &str,
        completed_at: &str,
    ) {
        let Some((child, subagent)) = context
            .subagent
            .as_ref()
            .and_then(|child| Some((child, self.subagents.get(child)?)))
        else {
            return;
        };
        let parent = Arc::clone(&subagent.parent);
        let native_task_ref = subagent.task["nativeTaskRef"].clone();
        let subagent_node = json!({
            "id": subagent.task["id"],
            "threadId": parent.thread_id,
            "runId": parent.run_id,
            "parentNodeId": parent.node_id,
            "rootNodeId": parent.node_id,
            "kind": "subagent",
            "status": status,
            "countsForRun": false,
            "providerThreadId": context.provider_thread["id"],
            "providerTurnId": parent.provider_turn_id,
            "nativeItemRef": native_task_ref,
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": subagent.started_at,
            "completedAt": completed_at,
        });
        self.emit_child_root(context, native_task_ref, status, Some(completed_at));
        let mut provider_thread = context.provider_thread.clone();
        provider_thread["status"] = json!("idle");
        provider_thread["updatedAt"] = json!(completed_at);
        self.emit_provider_thread(provider_thread);
        self.emit(node_updated(subagent_node));
        self.update_task(
            child,
            &TaskUpdate {
                status,
                completed_at: Some(completed_at),
                ..TaskUpdate::default()
            },
        );
        self.wake_parent(child, &parent, status);
    }

    /// Codex does not wake a completed parent turn, leaving child results unread. Only direct
    /// children wake an idle root turn; grandchildren report to their own parent, and running root
    /// turns receive results natively.
    fn wake_parent(&self, child: &str, parent: &TurnContext, status: &str) {
        let outcome = match status {
            "completed" => NotificationOutcome::Completed,
            "failed" => NotificationOutcome::Failed,
            _ => return,
        };
        let (Some(continuations), Some(subagent)) =
            (&self.continuations, self.subagents.get(child))
        else {
            return;
        };
        let parent_runs = self.turns.active.values().any(|active| {
            active.context.subagent.is_none()
                && active.context.provider_thread_id() == parent.provider_thread_id()
        });
        if parent.subagent.is_some()
            || parent_runs
            || self.capacity_retry_starts(parent.native_thread_id())
            || self
                .terminalized_non_completed
                .contains(&parent.native_turn_id)
        {
            return;
        }
        let task = &subagent.task;
        let text = CodexSubagentText {
            id: text_of(task, "id").unwrap_or_default(),
            status: text_of(task, "status").unwrap_or_default(),
            title: text_of(task, "title"),
            prompt: text_of(task, "prompt").unwrap_or_default(),
            result: text_of(task, "result"),
        };
        let mut request = ProviderContinuationRequest::new(
            &parent.thread_id,
            parent.provider_thread_id(),
            CODEX_PROVIDER,
            Some(codex_native_subagent_detail(&text)),
        );
        // The detail is the whole wake; Codex buffers no output for it.
        request.delivery = Some(ContinuationDelivery::MessageText);
        request.notification = background_work_notification(&[BackgroundWorkReport {
            kind: "subagent".to_owned(),
            label: codex_native_subagent_label(&text),
            child_thread_id: Some(subagent.child_thread_id.clone()),
            exit_code: None,
            outcome,
        }]);
        continuations.offer(request);
    }

    /// `updateSubagentSelection`. An absent `effort` or `tier` keeps what was known; a null one
    /// means that there is none.
    pub fn update_selection(
        &mut self,
        native_thread_id: &str,
        model: Option<&str>,
        effort: Option<&Value>,
        tier: Option<&Value>,
    ) {
        let Some(model) = trim_text(model) else {
            return;
        };
        let known = self
            .thread_selections
            .get(native_thread_id)
            .and_then(|selection| selection.options.clone());
        let options = if effort.is_none() && tier.is_none() {
            known
        } else {
            let mut options = known.unwrap_or_default();
            options.retain(|option| match option.id.as_str() {
                "reasoningEffort" => effort.is_none(),
                "serviceTier" => tier.is_none(),
                _ => false,
            });
            for (id, value) in [("reasoningEffort", effort), ("serviceTier", tier)] {
                if let Some(value) = trim_text(value.and_then(Value::as_str)) {
                    options.push(ProviderOptionSelection {
                        id: id.to_owned(),
                        value: OptionValue::String(value),
                    });
                }
            }
            Some(options)
        };
        let selection = ThreadSelection { model, options };
        self.thread_selections
            .insert(native_thread_id.to_owned(), selection.clone());
        let Some(subagent) = self.subagents.get_mut(native_thread_id) else {
            return;
        };
        let task = &mut subagent.task;
        let model_selection = selection.on_instance(&task["providerInstanceId"]);
        if same_selection(&task["modelSelection"], &model_selection) {
            return;
        }
        task["model"] = json!(selection.model);
        task["modelSelection"] = model_selection;
        task["updatedAt"] = json!(now_iso());
        let task = task.clone();
        self.emit_subagent(task);
    }

    /// What Codex answered when asked for a child's model; what it reported meanwhile is newer.
    pub fn child_model_read(&mut self, native_thread_id: &str, answer: &Value) {
        if !self.thread_selections.contains_key(native_thread_id) {
            self.update_selection(
                native_thread_id,
                text_of(answer, "model"),
                answer.get("reasoningEffort"),
                answer.get("serviceTier"),
            );
        }
    }

    /// `registerSubagentThread`.
    fn register_child(&mut self, context: &Arc<TurnContext>, new: &NewChild<'_>) {
        let native_thread_id = new.native_thread_id;
        if let Some(model) = new.model
            && !self.thread_selections.contains_key(native_thread_id)
        {
            self.update_selection(native_thread_id, Some(model), new.reasoning_effort, None);
        }
        if self.subagents.contains_key(native_thread_id) {
            return;
        }
        let now = now_iso();
        let native_item_id = format!("{}:{native_thread_id}", new.native_tool_call_id);
        let node_id = derive::node_from_provider_item(CODEX_PROVIDER, &native_item_id);
        let child_root_node_id = derive::node_from_provider_item(
            CODEX_PROVIDER,
            &format!("{native_item_id}:thread-root"),
        );
        let child_thread_id =
            self.id_allocator
                .subagent_thread(CODEX_PROVIDER, None, native_thread_id);
        let (turn_item_ordinal, _) = context.position(&native_item_id, None);
        let provider_thread_id = derive::provider_thread(CODEX_PROVIDER, None, native_thread_id);
        let selected = &context.input.model_selection;
        let instance_id = json!(selected.instance_id);
        let provider_thread = json!({
            "id": provider_thread_id,
            "driver": CODEX_PROVIDER,
            "providerInstanceId": instance_id,
            "providerSessionId": context.provider_thread["providerSessionId"],
            "appThreadId": child_thread_id,
            "ownerNodeId": null,
            "nativeThreadRef": native_ref(native_thread_id),
            "nativeConversationHeadRef": null,
            "status": "idle",
            "firstRunOrdinal": null,
            "lastRunOrdinal": null,
            "handoffIds": [],
            "forkedFrom": {
                "providerThreadId": context.provider_thread["id"],
                "providerTurnId": context.provider_turn_id,
            },
            "createdAt": now,
            "updatedAt": now,
        });
        let reported = self.thread_selections.get(native_thread_id);
        let model = reported.map_or(new.model, |selection| Some(selection.model.as_str()));
        let reported = reported.map(|selection| selection.on_instance(&instance_id));
        let mut task = json!({
            "id": node_id,
            "threadId": context.thread_id,
            "runId": context.run_id,
            "parentNodeId": context.node_id,
            "origin": "provider_native",
            "createdBy": "agent",
            "driver": CODEX_PROVIDER,
            "providerInstanceId": instance_id,
            "providerThreadId": provider_thread_id,
            "childThreadId": child_thread_id,
            "nativeTaskRef": codex_native_item_ref(&native_item_id),
            "prompt": new.prompt,
            "title": new.title,
            "model": model,
            "status": "running",
            "result": null,
            "startedAt": now,
            "completedAt": null,
            "updatedAt": now,
        });
        let has_model = model.is_some();
        // A child's effort can differ from the parent's. Until Codex reports it, show none.
        let model_selection = reported.clone().unwrap_or_else(|| {
            let options = selected.options.iter().flatten();
            json!({
                "instanceId": instance_id,
                "model": model.unwrap_or(&selected.model),
                "options": options
                    .filter(|option| option.id != "reasoningEffort")
                    .collect::<Vec<_>>(),
            })
        });
        if let Some(reported) = reported {
            task["modelSelection"] = reported;
        }
        let child_thread = make_subagent_child_thread(&MakeSubagentChildThreadInput {
            parent_thread: context.app_thread.clone(),
            child_thread_id: child_thread_id.clone(),
            parent_node_id: node_id.clone(),
            active_provider_thread_id: Some(provider_thread_id.clone()),
            provider_instance_id: selected.instance_id.clone(),
            model_selection,
            title: subagent_thread_title(&SubagentThreadTitleInput {
                parent_title: text_of(&context.app_thread, "title")
                    .unwrap_or_default()
                    .to_owned(),
                title: new.title.map(str::to_owned),
                prompt: new.prompt.to_owned(),
                ordinal: new.ordinal,
            }),
            now: json!(now),
            created_by: json!("agent"),
            creation_source: json!("provider"),
        });
        self.subagents.insert(
            native_thread_id.to_owned(),
            Subagent {
                parent: Arc::clone(context),
                provider_thread: provider_thread.clone(),
                child_thread: child_thread.clone(),
                child_root_node_id: child_root_node_id.clone(),
                child_thread_id: child_thread_id.clone(),
                native_turn_ids: HashSet::new(),
                started_at: now.clone(),
                turn_item_id: derive::turn_item_from_provider_item(CODEX_PROVIDER, &native_item_id),
                turn_item_ordinal,
                task,
            },
        );
        self.emit(ProviderAdapterV2Event::AppThreadCreated(AppThreadCreated {
            driver: CODEX_PROVIDER.to_owned(),
            app_thread: child_thread,
            create_only: None,
        }));
        self.emit(node_updated(json!({
            "id": node_id,
            "threadId": context.thread_id,
            "runId": context.run_id,
            "parentNodeId": context.node_id,
            "rootNodeId": context.node_id,
            "kind": "subagent",
            "status": "running",
            "countsForRun": false,
            "providerThreadId": provider_thread_id,
            "providerTurnId": context.provider_turn_id,
            "nativeItemRef": codex_native_item_ref(new.native_tool_call_id),
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": now,
            "completedAt": null,
        })));
        self.emit(node_updated(json!({
            "id": child_root_node_id,
            "threadId": child_thread_id,
            "runId": null,
            "parentNodeId": null,
            "rootNodeId": child_root_node_id,
            "kind": "root_turn",
            "status": "running",
            "countsForRun": false,
            "providerThreadId": provider_thread_id,
            "providerTurnId": null,
            "nativeItemRef": codex_native_item_ref(&native_item_id),
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": now,
            "completedAt": null,
        })));
        self.emit_provider_thread(provider_thread);
        if new.emit_initial_prompt && !new.prompt.is_empty() {
            self.emit_user_message(&format!("{native_item_id}:prompt"), |ids| {
                MakeSubagentConversationArtifactsInput {
                    sender_thread_id: Some(context.thread_id.clone()),
                    thread_id: child_thread_id,
                    root_node_id: child_root_node_id,
                    provider_thread_id: Some(provider_thread_id),
                    provider_turn_id: None,
                    text: new.prompt.to_owned(),
                    ordinal: 100,
                    now: json!(now),
                    ..ids
                }
            });
        }
        self.update_task(
            native_thread_id,
            &TaskUpdate {
                status: "running",
                ..TaskUpdate::default()
            },
        );
        for turn in self
            .pending_child_turns
            .remove(native_thread_id)
            .unwrap_or_default()
        {
            self.start_child_turn(native_thread_id, &turn);
        }
        if !has_model {
            self.chore(Chore::ReadChildModel {
                native_thread_id: native_thread_id.to_owned(),
            });
        }
    }

    /// A message to a child; `fill` completes what its native id does not tell.
    fn emit_user_message(
        &self,
        native_item_id: &str,
        fill: impl FnOnce(
            MakeSubagentConversationArtifactsInput,
        ) -> MakeSubagentConversationArtifactsInput,
    ) {
        let input = fill(MakeSubagentConversationArtifactsInput {
            message_id: derive::message_from_provider_item(CODEX_PROVIDER, native_item_id),
            sender_thread_id: None,
            turn_item_id: derive::turn_item_from_provider_item(CODEX_PROVIDER, native_item_id),
            thread_id: String::new(),
            root_node_id: String::new(),
            provider_thread_id: None,
            provider_turn_id: None,
            native_item_ref: Some(codex_native_item_ref(native_item_id)),
            role: ConversationRole::User,
            text: String::new(),
            workflow_script: None,
            ordinal: 0,
            now: Value::Null,
        });
        let artifacts = make_subagent_conversation_artifacts(&input);
        self.emit(ProviderAdapterV2Event::MessageUpdated(MessageUpdated {
            driver: CODEX_PROVIDER.to_owned(),
            message: artifacts.message,
        }));
        self.emit(turn_item_updated(artifacts.turn_item));
    }

    /// `emitSubagentUserMessage`: what a child is told after its first prompt.
    pub(super) fn child_user_message(
        &self,
        context: &TurnContext,
        item: &Value,
        started_at_ms: &Value,
    ) {
        let subagent = context
            .subagent
            .as_ref()
            .and_then(|child| self.subagents.get(child));
        let (Some(subagent), Some(native_item_id)) = (subagent, text_of(item, "id")) else {
            return;
        };
        let content = item["content"].as_array().map_or(&[][..], Vec::as_slice);
        let text = codex_user_message_text(content);
        if context.ordinal == 1 || text.is_empty() {
            return;
        }
        let (ordinal, started_at) =
            context.position(native_item_id, timestamp_from_ms(started_at_ms));
        self.emit_user_message(native_item_id, |ids| {
            MakeSubagentConversationArtifactsInput {
                sender_thread_id: Some(subagent.parent.thread_id.clone()),
                thread_id: context.thread_id.clone(),
                root_node_id: context.node_id.clone(),
                provider_thread_id: Some(context.provider_thread_id().to_owned()),
                provider_turn_id: Some(context.provider_turn_id.clone()),
                text,
                ordinal: i64::try_from(ordinal).unwrap_or(i64::MAX),
                now: json!(started_at),
                ..ids
            }
        });
    }

    /// `registerSubagentThreads` and `updateSubagentStates`: a finished `spawnAgent` call.
    pub(super) fn children_spawned(&mut self, context: &Arc<TurnContext>, item: &Value) {
        self.mark_subagent_usage(context);
        let children = item["receiverThreadIds"].as_array().into_iter().flatten();
        for (native_thread_id, ordinal) in children.filter_map(Value::as_str).zip(1..) {
            self.register_child(
                context,
                &NewChild {
                    native_thread_id,
                    native_tool_call_id: text_of(item, "id").unwrap_or_default(),
                    prompt: text_of(item, "prompt").unwrap_or_default(),
                    title: None,
                    model: text_of(item, "model").filter(|model| !model.is_empty()),
                    reasoning_effort: item.get("reasoningEffort"),
                    ordinal,
                    emit_initial_prompt: true,
                },
            );
        }
        self.update_child_states(item);
    }

    /// `registerSubagentActivity` of a child that started.
    pub(super) fn child_activity_started(&mut self, context: &Arc<TurnContext>, item: &Value) {
        self.mark_subagent_usage(context);
        let Some(native_thread_id) = text_of(item, "agentThreadId") else {
            return;
        };
        if item["kind"] != "started" {
            self.child_activity_ended(item);
            return;
        }
        let siblings = self
            .subagents
            .values()
            .filter(|subagent| subagent.parent.node_id == context.node_id)
            .count();
        self.register_child(
            context,
            &NewChild {
                native_thread_id,
                native_tool_call_id: text_of(item, "id").unwrap_or_default(),
                prompt: "",
                title: text_of(item, "agentPath"),
                model: None,
                reasoning_effort: None,
                ordinal: i64::try_from(siblings).unwrap_or(i64::MAX - 1) + 1,
                emit_initial_prompt: false,
            },
        );
    }

    fn child_activity_ended(&mut self, item: &Value) {
        if let (Some(native_thread_id), Some(status @ ("interrupted" | "completed"))) =
            (text_of(item, "agentThreadId"), text_of(item, "kind"))
        {
            self.update_task(
                native_thread_id,
                &TaskUpdate {
                    status,
                    ..TaskUpdate::default()
                },
            );
        }
    }

    /// `updateSubagentStates`.
    fn update_child_states(&mut self, item: &Value) {
        for (native_thread_id, state) in item["agentsStates"].as_object().into_iter().flatten() {
            let status = match text_of(state, "status") {
                Some("pendingInit") => "pending",
                Some("running") => "running",
                Some("interrupted") => "interrupted",
                Some("completed") => "completed",
                Some("errored" | "notFound") => "failed",
                Some("shutdown") => "cancelled",
                _ => continue,
            };
            self.update_task(
                native_thread_id,
                &TaskUpdate {
                    status,
                    result: text_of(state, "message").map(Some),
                    ..TaskUpdate::default()
                },
            );
        }
    }

    /// The part of `item/completed` that needs no turn: what happens to a child outlives the turn
    /// that started it. False when the item is something else.
    pub fn child_lifecycle(&mut self, payload: &Value) -> bool {
        let item = &payload["item"];
        let is_activity = match text_of(item, "type") {
            Some("subAgentActivity") => true,
            Some("collabAgentToolCall") => false,
            _ => return false,
        };
        let stopped = text_of(payload, "turnId")
            .is_some_and(|turn_id| self.terminalized_non_completed.contains(turn_id));
        if stopped {
            return true;
        }
        if is_activity && item["kind"] != "started" {
            self.child_activity_ended(item);
            return true;
        }
        if !is_activity && item["tool"] != "spawnAgent" {
            self.update_child_states(item);
            return true;
        }
        false
    }
}
