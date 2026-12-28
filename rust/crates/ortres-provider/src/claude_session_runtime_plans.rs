//! Plan projections (`emitClaudePlanProjection` in `ClaudeAdapterV2.ts`): a root `TodoWrite`
//! call's todo list, and the proposed plan `ExitPlanMode` hands to `canUseTool`.
//!
//! Each projection is a completed `todo_list` or `plan` node under the turn's root, the plan
//! artifact (`plan.updated`) and its turn item. A thread's newer plan of the same kind supersedes
//! the one before it. A proposed plan whose `ExitPlanMode` call is still held for the prompt echo
//! waits until that call starts.

use serde_json::{Value, json};

use super::{
    CLAUDE_PROVIDER, ClaudeSessionHost, ClaudeSessionRuntime, ToolCall, TurnContext, derive_id, iso,
};
use crate::adapter_event::{PlanUpdated, ProviderAdapterV2Event};
use crate::claude_plan_steps::{
    CLAUDE_TASK_TOOL_NAMES, PlanStep, PlanStepStatus, apply_claude_task_tool, claude_task_steps,
};
use crate::claude_tool_input::ClaudeNativeToolInput;
use crate::claude_tool_result::{ClaudeNativeToolOutput, claude_native_tool_output_value};

/// What one projection shows.
#[derive(Debug, Clone)]
pub(super) enum PlanProjection {
    /// A `TodoWrite` list (`claudeTodoSteps`).
    TodoList(Vec<PlanStep>),
    /// `ExitPlanMode`'s plan (`claudeProposedPlan`).
    ProposedPlan(String),
}

impl PlanProjection {
    fn kind(&self) -> &'static str {
        match self {
            PlanProjection::TodoList(_) => "todo_list",
            PlanProjection::ProposedPlan(_) => "proposed_plan",
        }
    }
}

/// The `ClaudeNativeToolInput` union as the plan helpers read it (`{ type, value }`).
pub(super) fn native_tool_input_json(input: &ClaudeNativeToolInput) -> Value {
    match input {
        ClaudeNativeToolInput::Record(record) => json!({ "type": "record", "value": record }),
        ClaudeNativeToolInput::NonRecord(value) => json!({ "type": "non_record", "value": value }),
    }
}

impl<H: ClaudeSessionHost> ClaudeSessionRuntime<H> {
    /// A task tool that ran updates the turn's todo list. Subagents write to the session's shared
    /// task store, so theirs do too.
    pub(super) fn apply_task_tool(
        &mut self,
        context: &mut TurnContext,
        call: &ToolCall,
        output: &ClaudeNativeToolOutput,
    ) {
        if !CLAUDE_TASK_TOOL_NAMES.contains(&call.tool_name.as_str()) {
            return;
        }
        let Some(native_thread_id) = self
            .query
            .as_ref()
            .map(|query| query.native_thread_id.clone())
        else {
            return;
        };
        let output = claude_native_tool_output_value(output).unwrap_or(Value::Null);
        // A structured TaskList already supplies a snapshot. Anything else, including a
        // subagent's text-only TaskList, needs Claude's persisted list once; afterward the cache
        // also records an unavailable store.
        let is_snapshot =
            call.tool_name == "TaskList" && output.get("tasks").is_some_and(Value::is_array);
        let cached = self.task_lists.get(&native_thread_id).cloned();
        let stored = if cached.is_none() && !is_snapshot {
            self.host
                .read_task_list(context.cwd.as_deref(), &native_thread_id)
        } else {
            None
        };
        let known = cached.flatten();
        let input = match &call.input {
            ClaudeNativeToolInput::Record(record) => Value::Object(record.clone()),
            ClaudeNativeToolInput::NonRecord(value) => value.clone(),
        };
        let base = known.clone().or_else(|| stored.clone()).unwrap_or_default();
        let tasks = apply_claude_task_tool(&base, &call.tool_name, &input, &output).or(stored);
        self.task_lists
            .insert(native_thread_id, tasks.clone().or(known));
        if let Some(tasks) = tasks {
            let native_item_id = format!("claude-tasks:{}", context.provider_turn_id);
            self.emit_plan_projection(
                context,
                &native_item_id,
                PlanProjection::TodoList(claude_task_steps(&tasks)),
            );
        }
    }

    /// `emitClaudePlanProjection`.
    pub(super) fn emit_plan_projection(
        &mut self,
        context: &mut TurnContext,
        native_item_id: &str,
        projection: PlanProjection,
    ) {
        let updated_at = iso(self.now());
        let kind = projection.kind();
        let projection_native_item_id = format!("{kind}:{native_item_id}");
        let plan_id = match context.plan_ids.get(&projection_native_item_id) {
            Some(existing) => existing.clone(),
            None => {
                // `idAllocator.allocate.plan`.
                let uuid = self.host.random_uuid();
                derive_id(&[
                    "plan",
                    "thread",
                    &context.thread_id,
                    "provider",
                    CLAUDE_PROVIDER,
                    "run",
                    &context.run_id,
                    &uuid,
                ])
            }
        };
        context
            .plan_ids
            .insert(projection_native_item_id.clone(), plan_id.clone());
        let node_id = derive_id(&[
            "node",
            "provider",
            CLAUDE_PROVIDER,
            "native-item",
            &projection_native_item_id,
        ]);
        let native_item_ref =
            json!({ "driver": CLAUDE_PROVIDER, "nativeId": native_item_id, "strength": "strong" });
        let ordinal = context.resolve_item_ordinal(&projection_native_item_id);
        let plan = match &projection {
            PlanProjection::TodoList(steps) => {
                let status = if steps
                    .iter()
                    .all(|step| step.status == PlanStepStatus::Completed)
                {
                    "completed"
                } else {
                    "active"
                };
                json!({
                    "id": plan_id,
                    "threadId": context.thread_id,
                    "runId": context.run_id,
                    "nodeId": node_id,
                    "kind": "todo_list",
                    "status": status,
                    "steps": steps,
                })
            }
            PlanProjection::ProposedPlan(markdown) => json!({
                "id": plan_id,
                "threadId": context.thread_id,
                "runId": context.run_id,
                "nodeId": node_id,
                "kind": "proposed_plan",
                "status": "active",
                "markdown": markdown,
            }),
        };
        let node = json!({
            "id": node_id,
            "threadId": context.thread_id,
            "runId": context.run_id,
            "parentNodeId": context.root_node_id,
            "rootNodeId": context.root_node_id,
            "kind": if kind == "todo_list" { "todo_list" } else { "plan" },
            "status": "completed",
            "countsForRun": false,
            "providerThreadId": context.provider_thread_id,
            "providerTurnId": context.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "runtimeRequestId": null,
            "checkpointScopeId": null,
            "startedAt": updated_at,
            "completedAt": updated_at,
        });
        let mut turn_item = json!({
            "id": derive_id(&[
                "turn-item",
                "provider",
                CLAUDE_PROVIDER,
                "native-item",
                &projection_native_item_id,
            ]),
            "threadId": context.thread_id,
            "runId": context.run_id,
            "nodeId": node_id,
            "providerThreadId": context.provider_thread_id,
            "providerTurnId": context.provider_turn_id,
            "nativeItemRef": native_item_ref,
            "parentItemId": null,
            "ordinal": ordinal,
            "status": "completed",
            "title": null,
            "startedAt": updated_at,
            "completedAt": updated_at,
            "updatedAt": updated_at,
            "type": kind,
            "planId": plan_id,
        });
        if let Some(object) = turn_item.as_object_mut() {
            match &projection {
                PlanProjection::TodoList(steps) => {
                    object.insert("steps".to_owned(), json!(steps));
                }
                PlanProjection::ProposedPlan(markdown) => {
                    object.insert("markdown".to_owned(), json!(markdown));
                    object.insert("streaming".to_owned(), json!(false));
                }
            }
        }
        let latest_plan_key = format!("{}:{kind}", context.thread_id);
        if let Some(previous) = self.latest_plan_by_kind.get(&latest_plan_key)
            && previous.get("id") != plan.get("id")
            && !(previous.get("kind") != Some(&json!("todo_list"))
                && previous.get("status") == Some(&json!("completed")))
        {
            let mut superseded = previous.clone();
            if let Some(object) = superseded.as_object_mut() {
                object.insert("status".to_owned(), json!("superseded"));
            }
            self.emit_plan(superseded);
        }
        self.emit_node(node);
        self.emit_plan(plan.clone());
        self.emit_turn_item(turn_item);
        self.latest_plan_by_kind.insert(latest_plan_key, plan);
    }

    fn emit_plan(&mut self, plan: Value) {
        self.events
            .push(ProviderAdapterV2Event::PlanUpdated(PlanUpdated {
                driver: CLAUDE_PROVIDER.to_owned(),
                plan,
            }));
    }

    /// `ExitPlanMode` in `canUseTool`: project the plan now, or once its held call starts.
    pub(super) fn project_proposed_plan(
        &mut self,
        context: &mut TurnContext,
        native_request_id: &str,
        markdown: Option<String>,
    ) {
        let Some(markdown) = markdown else {
            return;
        };
        if context.echo.held_tool_use_ids().contains(native_request_id) {
            self.held_proposed_plans
                .insert(native_request_id.to_owned(), markdown);
        } else {
            self.emit_plan_projection(
                context,
                native_request_id,
                PlanProjection::ProposedPlan(markdown),
            );
        }
    }
}
