//! The encoded result of a task, from what was read of its child.

use ortres_orchestration::orchestrator::{
    awaits_work, delegated_task_runs, subagent_result_for_run,
};
use ortres_orchestration::restart_background_note::delegated_task_result_run;
use ortres_provider::provider_core::server_subagent_projection::report_runs_among;
use ortres_provider::provider_core::server_subagent_projection::result_of_run::delegated_task_progress;
use ortres_shared::thread_links::{ThreadLink, format_thread_link};
use ortres_store::thread_records::records::ThreadRecords;
use serde_json::{Map, Value, json};

use super::super::task_state::{
    can_expose_task_run_result, delegated_task_run, ends_task_wait, has_pending_child_runs,
    is_terminal_task_status, latest_terminal_result_run, pending_task_approval, run_executed_model,
    task_result_transfer, task_status_for_run,
};
use super::super::{OrchestratorMcpError, Result, field, text_of, unset};
use crate::mcp::mcp_invocation_context::McpInvocationScope;

/// `ORCHESTRATOR_MCP_RUNNING_TASK_NEXT`.
pub(super) const RUNNING_TASK_NEXT: &str = "Completion wakes this thread. Do not wait on it or poll it. Continue other work, and end your turn when none is left.";

fn run_row<'a>(runs: &'a [Value], id: &str) -> Option<&'a Value> {
    runs.iter().find(|run| field(run, "id") == Some(id))
}

fn defect(error: impl std::fmt::Display) -> OrchestratorMcpError {
    OrchestratorMcpError::Defect(error.to_string())
}

/// The first half of `readTask` over a local child.
pub(super) struct ChildRead<'a> {
    task: &'a Value,
    controls: &'a ThreadRecords,
    child_run: Option<&'a Value>,
    task_result_run: Option<Value>,
    work_state: &'static str,
}

/// Which runs the result is read from.
pub(super) struct ResultPlan<'a> {
    held_for_restart: bool,
    terminal_run: Option<&'a Value>,
    report_runs: Vec<Value>,
    pub result_run_ids: Vec<String>,
}

fn work_state_of(progress: &Value) -> &'static str {
    match field(progress, "state") {
        Some("result_available") => "result_available",
        Some("waiting_for_children") => "waiting_for_children",
        _ => "working",
    }
}

impl<'a> ChildRead<'a> {
    pub fn of(task: &'a Value, controls: &'a ThreadRecords) -> Result<Self> {
        let task_id = text_of(task, "id");
        let child_run = delegated_task_run(controls, task);
        let has_followups =
            child_run.and_then(|run| field(run, "delegatedTaskId")) == Some(task_id);
        let (task_result_run, work_state) = if has_followups {
            let runs = delegated_task_runs(controls, task_id).map_err(defect)?;
            let result_run = delegated_task_result_run(&runs)
                .and_then(|run| run_row(&controls.runs, &run.id))
                .cloned();
            let state = if !is_terminal_task_status(task_status_for_run(result_run.as_ref())?) {
                "working"
            } else if awaits_work(controls, &runs, false).map_err(defect)? {
                "waiting_for_children"
            } else {
                "result_available"
            };
            (result_run, state)
        } else {
            let progress = delegated_task_progress(&json!({
                "runs": controls.runs,
                "messages": controls.messages,
                "subagents": controls.subagents,
                "providerThreads": controls.provider_threads,
            }));
            let result_run = Some(progress["resultRun"].clone()).filter(|run| !run.is_null());
            (result_run, work_state_of(&progress))
        };
        Ok(Self {
            task,
            controls,
            child_run,
            task_result_run,
            work_state,
        })
    }

    /// Whether `delegatedTaskResultPending` has to be asked.
    pub fn may_be_held(&self) -> bool {
        unset(self.task, "result") && self.work_state == "result_available"
    }

    pub fn delegated_task_id(&self) -> Option<&str> {
        self.child_run.and_then(|run| field(run, "delegatedTaskId"))
    }

    pub fn plan(&self, held_for_restart: bool) -> Result<ResultPlan<'a>> {
        let terminal_run = latest_terminal_result_run(
            self.controls,
            self.child_run,
            self.task_result_run.as_ref().filter(|_| held_for_restart),
        );
        // Only the task's own result looks back for its report, and only among its own runs.
        let report_runs: Vec<Value> = match &self.task_result_run {
            Some(run) if unset(self.task, "result") => {
                report_runs_among(&self.controls.runs, &self.controls.messages, run)
                    .into_iter()
                    .cloned()
                    .collect()
            }
            _ => Vec::new(),
        };
        let mut result_run_ids: Vec<String> = Vec::new();
        let ids = [self.task_result_run.as_ref(), terminal_run]
            .into_iter()
            .flatten()
            .chain(&report_runs)
            .filter_map(|run| field(run, "id"));
        for id in ids {
            if !result_run_ids.iter().any(|known| known == id) {
                result_run_ids.push(id.to_owned());
            }
        }
        Ok(ResultPlan {
            held_for_restart,
            terminal_run,
            report_runs,
            result_run_ids,
        })
    }

    fn status(&self, work_state: &str) -> Result<&'static str> {
        if !unset(self.task, "result") {
            return match field(self.task, "status") {
                Some("completed") => Ok("completed"),
                Some("failed") => Ok("failed"),
                Some("cancelled") => Ok("cancelled"),
                Some("interrupted") => Ok("interrupted"),
                _ => task_status_for_run(self.child_run),
            };
        }
        let run_status = task_status_for_run(self.task_result_run.as_ref().or(self.child_run))?;
        Ok(if work_state == "result_available" {
            // A cancelled task's finished turn settles it as interrupted.
            if self.task.get("cancelledRunId").is_some() && run_status == "completed" {
                "interrupted"
            } else {
                run_status
            }
        } else if run_status == "queued" || run_status == "starting" {
            run_status
        } else {
            "running"
        })
    }

    /// The second half of `readTask`: `results` holds the messages and turn items of the runs
    /// that `plan` names.
    pub fn result(
        &self,
        scope: &McpInvocationScope,
        plan: &ResultPlan<'_>,
        results: ThreadRecords,
        wait_timed_out: bool,
    ) -> Result<Value> {
        let task = self.task;
        let controls = self.controls;
        let child_run = self.child_run;
        let task_result_run = self.task_result_run.as_ref();
        let terminal_run = plan.terminal_run;
        let mut child = controls.clone();
        child.messages.extend(results.messages);
        child.turn_items = results.turn_items;
        let result_text = |run: &Value| {
            let mut projection = child.clone();
            projection.runs =
                if field(run, "id") == task_result_run.and_then(|run| field(run, "id")) {
                    plan.report_runs.clone()
                } else {
                    Vec::new()
                };
            subagent_result_for_run(&projection, run)["text"].clone()
        };
        let work_state = if !unset(task, "result") {
            "result_available"
        } else if plan.held_for_restart {
            "working"
        } else {
            self.work_state
        };
        let status = self.status(work_state)?;
        let summary = if !unset(task, "result") {
            task["result"].clone()
        } else {
            match task_result_run {
                Some(run) if is_terminal_task_status(status) => result_text(run),
                _ => Value::Null,
            }
        };
        let thread_id = scope
            .thread
            .as_ref()
            .map_or("", |thread| thread.thread_id.as_str());
        let child_thread_id = text_of(task, "childThreadId");
        let transfers: Vec<&Value> = controls
            .context_transfers
            .iter()
            .filter(|transfer| {
                field(transfer, "type") == Some("subagent_result")
                    && field(transfer, "sourceThreadId") == Some(child_thread_id)
                    && field(transfer, "targetThreadId") == Some(thread_id)
            })
            .collect();
        let run_id = |run: Option<&Value>| run.and_then(|run| field(run, "id")).map(str::to_owned);
        let transfer_for = |run: Option<&Value>| -> Result<Value> {
            if !can_expose_task_run_result(run)? {
                return Ok(Value::Null);
            }
            let id = run.and_then(|run| field(run, "id"));
            let of_run = transfers
                .iter()
                .find(|transfer| field(&transfer["sourcePoint"], "runId") == id)
                .or_else(|| {
                    (id == child_run.and_then(|run| field(run, "id")))
                        .then(|| {
                            transfers
                                .iter()
                                .find(|transfer| transfer["sourcePoint"].get("runId").is_none())
                        })
                        .flatten()
                });
            Ok(of_run.map_or(Value::Null, |transfer| transfer["id"].clone()))
        };
        let result_transfer = task_result_transfer(thread_id, &child, task);
        let terminal_status = match terminal_run {
            Some(run) => Some(task_status_for_run(Some(run))?),
            None => None,
        };
        let terminal_summary = match terminal_run {
            Some(run) if can_expose_task_run_result(Some(run))? => {
                if run_id(Some(run)) == run_id(child_run) {
                    summary.clone()
                } else {
                    result_text(run)
                }
            }
            _ => Value::Null,
        };
        let transfer_id = result_transfer.map_or(Value::Null, |transfer| transfer["id"].clone());
        let terminal_transfer_id = transfer_for(terminal_run)?;
        let execution_run = if unset(task, "result") {
            task_result_run.or(child_run)
        } else {
            result_transfer
                .and_then(|transfer| field(&transfer["sourcePoint"], "runId"))
                .and_then(|id| run_row(&controls.runs, id))
                .or(child_run)
        };
        let present = |value: Option<&Value>| value.filter(|value| !value.is_null()).cloned();
        let selection = present(execution_run.and_then(|run| run.get("modelSelection")))
            .or_else(|| present(controls.thread.get("modelSelection")))
            .unwrap_or_else(
                || json!({ "instanceId": task["providerInstanceId"], "model": task["model"] }),
            );
        let link = format_thread_link(
            &ThreadLink {
                environment_id: Some(scope.environment_id.clone()),
                thread_id: child_thread_id.to_owned(),
            },
            field(&controls.thread, "title"),
        );
        let terminal = is_terminal_task_status(status);
        let disposed = field(&task["completionDelivery"], "state") == Some("disposed");
        let has_question = !terminal
            && controls.runtime_requests.iter().any(|request| {
                request["kind"] == "user_input"
                    && request["status"] == "pending"
                    && request["responseCapability"]["type"] == "live"
            });
        let approval = if terminal || disposed {
            Value::Null
        } else {
            pending_task_approval(controls, text_of(task, "id"), child_run)
        };
        let mut result = Map::new();
        let mut set = |key: &str, value: Value| result.insert(key.to_owned(), value);
        set("taskId", task["id"].clone());
        set("childThreadId", json!(child_thread_id));
        set("link", json!(link));
        set("childRunId", json!(run_id(child_run)));
        set("childNodeId", task["id"].clone());
        set("status", json!(status));
        set("workState", json!(work_state));
        set(
            "hasPendingChildRuns",
            json!(has_pending_child_runs(&child, child_run)),
        );
        set("latestTerminalRunId", json!(run_id(terminal_run)));
        set(
            "latestTerminalStatus",
            json!(terminal_status.filter(|status| is_terminal_task_status(status))),
        );
        set(
            "latestTerminalSummary",
            if terminal_summary == summary {
                Value::Null
            } else {
                terminal_summary
            },
        );
        set(
            "latestTerminalResultContextTransferId",
            if terminal_transfer_id == transfer_id {
                Value::Null
            } else {
                terminal_transfer_id
            },
        );
        set("providerInstanceId", selection["instanceId"].clone());
        set("model", selection["model"].clone());
        set("executedModel", run_executed_model(controls, execution_run));
        set(
            "options",
            present(selection.get("options")).unwrap_or_else(|| json!([])),
        );
        set("summary", summary);
        set("resultContextTransferId", transfer_id);
        set("hasPendingQuestion", json!(has_question));
        set("pendingApproval", approval);
        set("waitTimedOut", json!(wait_timed_out));
        let mut result = Value::Object(result);
        if !ends_task_wait(&result) && !disposed {
            result["next"] = json!(RUNNING_TASK_NEXT);
        }
        Ok(result)
    }
}

/// A task in a linked environment: how far it is there, or its result once its row holds one.
pub(super) fn remote_result(task: &Value, status: &str, wait_timed_out: bool) -> Value {
    let is_done = !unset(task, "result");
    let mut result = Map::new();
    let mut set = |key: &str, value: Value| result.insert(key.to_owned(), value);
    set("taskId", task["id"].clone());
    set("childThreadId", Value::Null);
    if let Some(remote) = task.get("remoteChild") {
        set(
            "remoteChild",
            json!({
                "environmentId": remote["environmentId"],
                "threadId": remote["threadId"],
                "label": remote["label"],
            }),
        );
        let link = format_thread_link(
            &ThreadLink {
                environment_id: field(remote, "environmentId").map(str::to_owned),
                thread_id: text_of(remote, "threadId").to_owned(),
            },
            field(remote, "title"),
        );
        set("link", json!(link));
    }
    set("childRunId", Value::Null);
    set("childNodeId", task["id"].clone());
    set("status", json!(status));
    let work_state = if is_done {
        "result_available"
    } else {
        "working"
    };
    set("workState", json!(work_state));
    set("hasPendingChildRuns", json!(false));
    set("latestTerminalRunId", Value::Null);
    set("latestTerminalStatus", json!(is_done.then_some(status)));
    set("latestTerminalSummary", task["result"].clone());
    set("latestTerminalResultContextTransferId", Value::Null);
    set("providerInstanceId", task["providerInstanceId"].clone());
    set("model", task["model"].clone());
    set(
        "executedModel",
        task.get("executedModel").cloned().unwrap_or(Value::Null),
    );
    set("summary", task["result"].clone());
    set("resultContextTransferId", Value::Null);
    // Its questions and approvals are answered in the environment it runs in.
    set("hasPendingQuestion", json!(false));
    set("pendingApproval", Value::Null);
    set("waitTimedOut", json!(wait_timed_out));
    Value::Object(result)
}
