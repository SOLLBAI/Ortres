//! A thread as the list and read tools show it.

use ortres_orchestration::thread_management_service::{latest_active_run, latest_run};
use ortres_orchestration::thread_settlement_service::is_snoozed;
use ortres_shared::agent_awareness::background_work_holds_completion;
use ortres_shared::date_parse::date_parse;
use ortres_store::thread_pull_requests::{
    ThreadPullRequestKeySource, normalize_thread_pull_request_key, visible_thread_pull_requests,
};
use ortres_store::thread_records::records::ThreadRecords;
use serde_json::{Map, Value, json};

use super::task_state::run_executed_model;
use super::{OrchestratorMcpService, Result, field, link_for, text_of, unset};
use crate::mcp::mcp_invocation_context::McpInvocationScope;

const THREAD_PULL_REQUEST_PREVIEW_LIMIT: usize = 5;

/// A JSON object built in the order its keys are given.
pub(super) fn object<const N: usize>(entries: [(&str, Value); N]) -> Map<String, Value> {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// Copies `key` when the record has it: an `undefined` property is left out.
pub(super) fn copy_present(into: &mut Map<String, Value>, record: &Value, key: &str) {
    if let Some(value) = record.get(key) {
        into.insert(key.to_owned(), value.clone());
    }
}

/// `record[key] ?? null`.
pub(super) fn or_null(record: &Value, key: &str) -> Value {
    record.get(key).cloned().unwrap_or(Value::Null)
}

fn settlement(into: &mut Map<String, Value>, thread: &Value) {
    let settled = thread["settledOverride"] == "settled";
    let settled_at = if settled {
        or_null(thread, "settledAt")
    } else {
        Value::Null
    };
    into.insert("settled".to_owned(), json!(settled));
    into.insert("settledAt".to_owned(), settled_at);
}

fn snooze(into: &mut Map<String, Value>, shell: &Value, now_ms: i64) {
    let snoozed = is_snoozed(shell, now_ms);
    let until = if snoozed {
        or_null(shell, "snoozedUntil")
    } else {
        Value::Null
    };
    into.insert("snoozed".to_owned(), json!(snoozed));
    into.insert("snoozedUntil".to_owned(), until);
}

/// `threadBackgroundWork`: provider-internal ids stay out.
fn background_work(into: &mut Map<String, Value>, shell: &Value) {
    let tasks: Vec<Value> = pending_background_tasks(shell)
        .iter()
        .map(|task| {
            let kind = match text_of(task, "kind") {
                kind @ ("subagent" | "command" | "monitor") => kind,
                _ => "background_task",
            };
            let mut shown = object([("taskId", or_null(task, "taskId")), ("kind", json!(kind))]);
            copy_present(&mut shown, task, "description");
            copy_present(&mut shown, task, "awaited");
            if kind == "subagent" {
                copy_present(&mut shown, task, "childThreadId");
            }
            Value::Object(shown)
        })
        .collect();
    into.insert(
        "blockedOnThreadWait".to_owned(),
        json!(shell["blockedOnThreadWait"] == true),
    );
    into.insert("pendingBackgroundTasks".to_owned(), Value::Array(tasks));
}

fn pending_background_tasks(shell: &Value) -> &[Value] {
    shell["pendingBackgroundTasks"]
        .as_array()
        .map_or(&[], |tasks| tasks.as_slice())
}

/// `threadStatus`: awaited background work keeps a thread live after its turn ends.
pub(super) fn thread_status<'a>(
    active: Option<&'a str>,
    settled: &'a str,
    shell: &Value,
) -> &'a str {
    if let Some(active) = active {
        return active;
    }
    if settled != "failed" && background_work_holds_completion(pending_background_tasks(shell)) {
        return "waiting";
    }
    settled
}

/// `listedThreadStatus`.
pub(super) fn listed_status(shell: &Value) -> &str {
    thread_status(
        field(shell, "activityRunStatus"),
        text_of(shell, "status"),
        shell,
    )
}

fn pull_request_updated_at_ms(link: &Value) -> i64 {
    let at = field(&link["snapshot"], "updatedAt").or_else(|| field(link, "linkedAt"));
    at.and_then(date_parse).unwrap_or_default()
}

impl OrchestratorMcpService {
    /// `threadPullRequests`.
    fn pull_requests(
        &self,
        into: &mut Map<String, Value>,
        record: &Value,
        include_links: bool,
    ) -> Result<()> {
        let links = record["pullRequests"]
            .as_array()
            .map_or(&[] as &[Value], |links| links.as_slice());
        let visible = visible_thread_pull_requests(links);
        if !include_links {
            into.insert("pullRequestCount".to_owned(), json!(visible.len()));
            return Ok(());
        }
        let mut open: Vec<&Value> = visible
            .iter()
            .filter(|link| {
                let state = field(&link["snapshot"], "state");
                state != Some("merged") && state != Some("closed")
            })
            .collect();
        open.sort_by_key(|link| {
            (
                std::cmp::Reverse(link.get("watch").is_some()),
                std::cmp::Reverse(pull_request_updated_at_ms(link)),
            )
        });
        let shown = open
            .iter()
            .take(THREAD_PULL_REQUEST_PREVIEW_LIMIT)
            .map(|link| {
                let source = ThreadPullRequestKeySource::from(*link);
                let key = normalize_thread_pull_request_key(self.hosts.as_ref(), &source);
                Ok(json!({
                    "host": key.host,
                    "repository": link["repository"],
                    "number": link["number"],
                    "url": link["url"],
                    "source": link["source"],
                    "state": link["snapshot"].get("state").cloned().unwrap_or(Value::Null),
                    "watching": link.get("watch").is_some(),
                    "watchStartedAt": link["watch"].get("startedAt").cloned().unwrap_or(Value::Null),
                }))
            })
            .collect::<Result<Vec<Value>>>()?;
        into.insert("pullRequests".to_owned(), Value::Array(shown));
        into.insert("pullRequestCount".to_owned(), json!(visible.len()));
        into.insert("openPullRequestCount".to_owned(), json!(open.len()));
        Ok(())
    }

    /// `listItemFromShell`.
    pub(super) fn list_item(
        &self,
        scope: &McpInvocationScope,
        shell: &Value,
        now_ms: i64,
    ) -> Result<Value> {
        let id = text_of(shell, "id");
        let link = link_for(scope, id, text_of(shell, "title"))?;
        let mut item = object([
            ("threadId", json!(id)),
            ("projectId", or_null(shell, "projectId")),
            ("title", or_null(shell, "title")),
            ("link", json!(link)),
            ("createdBy", or_null(shell, "createdBy")),
            ("creationSource", or_null(shell, "creationSource")),
            ("status", json!(listed_status(shell))),
            (
                "waitingForInput",
                json!(shell["pendingRuntimeRequest"] != Value::Null),
            ),
            ("latestRunId", or_null(shell, "latestRunId")),
            (
                "providerInstanceId",
                or_null(&shell["modelSelection"], "instanceId"),
            ),
            ("model", or_null(&shell["modelSelection"], "model")),
            ("runtimeMode", or_null(shell, "runtimeMode")),
            ("interactionMode", or_null(shell, "interactionMode")),
            ("linkedPullRequest", or_null(shell, "linkedPullRequest")),
        ]);
        self.pull_requests(&mut item, shell, true)?;
        settlement(&mut item, shell);
        snooze(&mut item, shell, now_ms);
        item.insert("pinned".to_owned(), json!(!unset(shell, "pinnedAt")));
        background_work(&mut item, shell);
        let lineage = &shell["lineage"];
        item.insert(
            "parentThreadId".to_owned(),
            or_null(lineage, "parentThreadId"),
        );
        item.insert(
            "relationshipToParent".to_owned(),
            or_null(lineage, "relationshipToParent"),
        );
        if !unset(shell, "delegatedFrom") {
            copy_present(&mut item, shell, "delegatedFrom");
        }
        item.insert("itemCount".to_owned(), or_null(shell, "visibleItemCount"));
        item.insert("createdAt".to_owned(), or_null(shell, "createdAt"));
        item.insert("updatedAt".to_owned(), or_null(shell, "updatedAt"));
        Ok(Value::Object(item))
    }

    /// `threadDetail`.
    pub(super) fn thread_detail(
        &self,
        scope: &McpInvocationScope,
        records: &ThreadRecords,
        counts: ThreadCounts,
        shell: &Value,
    ) -> Result<Value> {
        let thread = &records.thread;
        let id = text_of(thread, "id");
        let latest = latest_run(&records.runs);
        let active = latest_active_run(&records.runs);
        let status = thread_status(
            active.and_then(|run| field(run, "status")),
            latest
                .and_then(|run| field(run, "status"))
                .unwrap_or("idle"),
            shell,
        );
        let run_id = |run: Option<&Value>| run.map_or(Value::Null, |run| or_null(run, "id"));
        let link = link_for(scope, id, text_of(thread, "title"))?;
        let mut detail = object([
            ("threadId", json!(id)),
            ("projectId", or_null(thread, "projectId")),
            ("title", or_null(thread, "title")),
            ("link", json!(link)),
            ("createdBy", or_null(thread, "createdBy")),
            ("creationSource", or_null(thread, "creationSource")),
            ("status", json!(status)),
            ("latestRunId", run_id(latest)),
            ("activeRunId", run_id(active)),
            (
                "providerInstanceId",
                or_null(&thread["modelSelection"], "instanceId"),
            ),
            ("model", or_null(&thread["modelSelection"], "model")),
            ("runtimeMode", or_null(thread, "runtimeMode")),
            ("interactionMode", or_null(thread, "interactionMode")),
            ("linkedPullRequest", or_null(thread, "linkedPullRequest")),
        ]);
        self.pull_requests(&mut detail, thread, counts.first_page)?;
        detail.insert(
            "titleRegeneration".to_owned(),
            or_null(thread, "titleRegeneration"),
        );
        detail.insert(
            "lastTitleRegeneration".to_owned(),
            or_null(thread, "lastTitleRegeneration"),
        );
        detail.insert("branch".to_owned(), or_null(thread, "branch"));
        detail.insert("worktreePath".to_owned(), or_null(thread, "worktreePath"));
        let lineage = &thread["lineage"];
        detail.insert(
            "parentThreadId".to_owned(),
            or_null(lineage, "parentThreadId"),
        );
        detail.insert(
            "relationshipToParent".to_owned(),
            or_null(lineage, "relationshipToParent"),
        );
        if !unset(thread, "delegatedFrom") {
            copy_present(&mut detail, thread, "delegatedFrom");
        }
        detail.insert("runCount".to_owned(), json!(counts.runs));
        detail.insert("itemCount".to_owned(), json!(counts.items));
        let pending = records
            .runtime_requests
            .iter()
            .filter(|request| request["status"] == "pending")
            .count();
        detail.insert("pendingRequestCount".to_owned(), json!(pending));
        detail.insert("archived".to_owned(), json!(!unset(thread, "archivedAt")));
        settlement(&mut detail, thread);
        snooze(&mut detail, shell, (self.now_ms)());
        detail.insert("pinned".to_owned(), json!(!unset(shell, "pinnedAt")));
        background_work(&mut detail, shell);
        detail.insert("createdAt".to_owned(), or_null(thread, "createdAt"));
        detail.insert("updatedAt".to_owned(), or_null(thread, "updatedAt"));
        Ok(Value::Object(detail))
    }
}

/// What `threadDetail` is told apart from the records.
#[derive(Debug, Clone, Copy)]
pub(super) struct ThreadCounts {
    pub runs: i64,
    pub items: i64,
    pub first_page: bool,
}

/// `threadRun`.
pub(super) fn thread_run(records: &ThreadRecords, run: &Value) -> Value {
    let selection = &run["modelSelection"];
    json!({
        "runId": run["id"],
        "ordinal": run["ordinal"],
        "status": run["status"],
        "providerInstanceId": selection["instanceId"],
        "model": selection["model"],
        "executedModel": run_executed_model(records, Some(run)),
        "requestedAt": run["requestedAt"],
        "startedAt": run["startedAt"],
        "completedAt": run["completedAt"],
    })
}
