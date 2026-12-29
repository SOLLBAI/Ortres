//! `readThread`.

use std::collections::HashSet;

use futures::future::BoxFuture;
use ortres_orchestration::orchestrator::subagent_result_for_run;
use ortres_provider::provider_core::server_subagent_projection::{
    SUBAGENT_RESULT_TURN_ITEM_TYPES, subagent_stop_notice,
};
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use ortres_store::timeline_page::{TimelinePageOptions, TimelineView};
use serde_json::{Value, json};

use super::inputs::{Arguments, clamped, integer, non_negative, optional, trimmed};
use super::task_state::{
    delegated_task_run, is_terminal_task_status, task_result_transfer, task_status_for_run,
};
use super::timeline::{ItemInput, MessagesByThread, items_within_budget};
use super::views::{ThreadCounts, or_null, thread_run};
use super::{
    OrchestratorMcpService, ReadableThread, Result, field, orchestration_error, owned, text_of,
};
use crate::mcp::mcp_invocation_context::McpInvocationScope;

const DEFAULT_THREAD_READ_LIMIT: u64 = 10;
const DEFAULT_THREAD_RUN_LIMIT: u64 = 10;
const DEFAULT_THREAD_ITEM_MAX_CHARS: u64 = 500;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadReadInput {
    pub thread_id: String,
    pub item_id: Option<String>,
    pub text_offset: Option<u64>,
    pub view: Option<TimelineView>,
    pub after_position: Option<i64>,
    pub before_position: Option<u64>,
    pub limit: Option<u64>,
    pub run_limit: Option<u64>,
    pub max_chars_per_item: Option<u64>,
}

fn view(value: &Value) -> Option<TimelineView> {
    match value.as_str()? {
        "messages" => Some(TimelineView::Messages),
        "activity" => Some(TimelineView::Activity),
        _ => None,
    }
}

impl ThreadReadInput {
    pub fn decode(arguments: &Arguments) -> Option<Self> {
        Some(Self {
            thread_id: trimmed(arguments.get("threadId")?)?,
            item_id: optional(arguments, "itemId", trimmed)?,
            text_offset: optional(arguments, "textOffset", non_negative)?,
            view: optional(arguments, "view", view)?,
            after_position: optional(arguments, "afterPosition", |value| {
                integer(value).filter(|position| *position >= -1)
            })?,
            before_position: optional(arguments, "beforePosition", non_negative)?,
            limit: optional(arguments, "limit", clamped(100))?,
            run_limit: optional(arguments, "runLimit", clamped(50))?,
            max_chars_per_item: optional(arguments, "maxCharsPerItem", clamped(20_000))?,
        })
    }
}

/// `readTask(scope, taskId, false, true, "thread-read-acknowledge")`, which the task tools own.
pub trait AcknowledgeTaskRead: Send + Sync {
    fn acknowledge<'a>(
        &'a self,
        scope: &'a McpInvocationScope,
        task_id: &'a str,
    ) -> BoxFuture<'a, Result<()>>;
}

/// Every task `direct_app_owned_child_tasks` can answer, so only those are loaded.
fn direct_child_task_ids(target: &ThreadRecords, returned: &HashSet<&str>) -> Vec<String> {
    let forked = &target.thread["forkedFrom"];
    let mut ids: Vec<String> = Vec::new();
    let original = (forked["type"] == "node")
        .then(|| field(forked, "nodeId"))
        .flatten();
    let of_runs = target
        .runs
        .iter()
        .filter(|run| returned.contains(text_of(run, "id")))
        .filter_map(|run| field(run, "delegatedTaskId"));
    for id in original.into_iter().chain(of_runs) {
        if !ids.iter().any(|known| known == id) {
            ids.push(id.to_owned());
        }
    }
    ids
}

fn direct_app_owned_child_tasks<'a>(
    parent: &Value,
    subagents: &'a [Value],
    target: &ThreadRecords,
    returned: &HashSet<&str>,
) -> Vec<&'a Value> {
    let parent_id = field(parent, "id");
    let lineage = &target.thread["lineage"];
    if field(lineage, "parentThreadId") != parent_id
        || field(lineage, "relationshipToParent") != Some("subagent")
    {
        return Vec::new();
    }
    let child_id = field(&target.thread, "id");
    let forked = &target.thread["forkedFrom"];
    let forked_from = (forked["type"] == "node")
        .then(|| field(forked, "nodeId"))
        .flatten();
    let is_of_child =
        |task: &Value| task["origin"] == "app_owned" && field(task, "childThreadId") == child_id;
    let original = subagents
        .iter()
        .find(|task| {
            is_of_child(task)
                && field(task, "threadId") == parent_id
                && field(task, "id") == forked_from
        })
        .and_then(|task| field(task, "id"));
    let task_ids: HashSet<Option<&str>> = target
        .runs
        .iter()
        .filter(|run| returned.contains(text_of(run, "id")))
        .map(|run| field(run, "delegatedTaskId").or(original))
        .collect();
    subagents
        .iter()
        .filter(|task| task_ids.contains(&field(task, "id")) && is_of_child(task))
        .collect()
}

/// `pageIncludesTerminalTaskResult`.
fn page_includes_terminal_task_result(
    parent_thread_id: &str,
    items: &[Value],
    task: &Value,
    target: &ThreadRecords,
) -> Result<bool> {
    let Some(transfer) = task_result_transfer(parent_thread_id, target, task) else {
        return Ok(false);
    };
    let run = match field(&transfer["sourcePoint"], "runId") {
        None => delegated_task_run(target, task),
        Some(id) => target.runs.iter().find(|run| field(run, "id") == Some(id)),
    };
    let Some(run) = run else {
        return Ok(false);
    };
    if !is_terminal_task_status(task_status_for_run(Some(run))?) {
        return Ok(false);
    }
    let result = subagent_result_for_run(target, run);
    let turn_item = field(&result, "turnItemId");
    let message = field(&result, "messageId");
    if turn_item.is_none() && message.is_none() {
        return Ok(false);
    }
    let thread_id = field(&target.thread, "id");
    let on_page = |matches: &dyn Fn(&Value) -> bool| {
        items.iter().any(|item| {
            field(item, "sourceThreadId") == thread_id
                && matches(item)
                && !item["text"].is_null()
                && item["textTruncated"] == false
        })
    };
    // The result ends with the stop reason, so the page shows it only when it has both.
    let projection = json!({ "turnItems": target.turn_items });
    let notice = subagent_stop_notice(&projection, run);
    Ok(on_page(&|item| {
        (turn_item.is_some() && field(item, "itemId") == turn_item)
            || (message.is_some()
                && item["type"] == "assistant_message"
                && field(item, "messageId") == message)
    }) && notice
        .is_none_or(|notice| on_page(&|item| field(item, "itemId") == field(notice, "id"))))
}

impl OrchestratorMcpService {
    async fn page_messages(&self, rows: &[Value]) -> Result<MessagesByThread> {
        let mut by_thread: Vec<(&str, Vec<String>)> = Vec::new();
        for row in rows {
            let item = &row["item"];
            if item["type"] != "user_message" && item["type"] != "assistant_message" {
                continue;
            }
            let thread_id = text_of(row, "sourceThreadId");
            let message_id = text_of(item, "messageId").to_owned();
            match by_thread.iter_mut().find(|(id, _)| *id == thread_id) {
                Some((_, ids)) => ids.push(message_id),
                None => by_thread.push((thread_id, vec![message_id])),
            }
        }
        let mut messages = MessagesByThread::new();
        for (thread_id, ids) in by_thread {
            let filter = ProjectionRecordFilter {
                message_ids: Some(ids),
                ..ProjectionRecordFilter::default()
            };
            let fields = [ProjectionRecordField::Messages];
            let records = self.threads.get_thread_records(thread_id, &fields, filter);
            let records = records.await.map_err(|error| orchestration_error(&error))?;
            messages.insert(thread_id.to_owned(), records.messages);
        }
        Ok(messages)
    }

    pub async fn read_thread(
        &self,
        scope: &McpInvocationScope,
        input: ThreadReadInput,
        tasks: &dyn AcknowledgeTaskRead,
    ) -> Result<Value> {
        let run_limit = input.run_limit.unwrap_or(DEFAULT_THREAD_RUN_LIMIT);
        let run_limit = u32::try_from(run_limit).unwrap_or(u32::MAX);
        let ReadableThread {
            parent,
            target,
            shell,
            run_count,
        } = self
            .load_readable_thread(scope, &input.thread_id, run_limit)
            .await?;
        let view = input.view.unwrap_or(TimelineView::Messages);
        let limit = input.limit.unwrap_or(DEFAULT_THREAD_READ_LIMIT);
        let max_chars = input
            .max_chars_per_item
            .unwrap_or(DEFAULT_THREAD_ITEM_MAX_CHARS);
        let newest_first = input.before_position.is_some() || input.after_position.is_none();
        let before = newest_first.then(|| {
            input
                .before_position
                .map_or(f64::INFINITY, |position| position as f64)
        });
        let options = TimelinePageOptions {
            after_position: input.after_position.map(|position| position as f64),
            before_position: before,
            item_id: input.item_id.clone(),
            attachment_id: None,
            view: Some(view),
            limit: limit as f64,
        };
        let timeline = self
            .threads
            .get_timeline_page(&input.thread_id, &options)
            .await
            .map_err(|error| orchestration_error(&error))?;
        let messages = self.page_messages(&timeline.items).await?;
        let first_page = input.after_position.is_none()
            && input.item_id.is_none()
            && input.before_position.is_none_or(|position| {
                i64::try_from(position).unwrap_or(i64::MAX) >= timeline.total_items
            });
        let counts = ThreadCounts {
            runs: run_count,
            items: timeline.total_items,
            first_page,
        };
        let thread = self.thread_detail(scope, &target, counts, &shell)?;
        let mut runs: Vec<&Value> = target.runs.iter().collect();
        runs.sort_by_key(|run| std::cmp::Reverse(run["ordinal"].as_i64()));
        let recent_runs: Vec<Value> = runs
            .into_iter()
            .take(run_limit as usize)
            .map(|run| thread_run(&target, run))
            .collect();
        let text_offset = input
            .item_id
            .as_ref()
            .map_or(0, |_| input.text_offset.unwrap_or(0));
        let inputs: Vec<ItemInput<'_>> = timeline
            .items
            .iter()
            .map(|row| ItemInput {
                row,
                max_chars: usize::try_from(max_chars).unwrap_or(usize::MAX),
                text_offset: usize::try_from(text_offset).unwrap_or(usize::MAX),
                messages: &messages,
            })
            .collect();
        let envelope = json!({
            "thread": thread,
            "recentRuns": recent_runs,
            "items": [],
            "nextPosition": null,
            "hasMore": false,
            "earlierPosition": null,
        });
        let (items, start) = items_within_budget(&envelope, &inputs, newest_first)?;
        let returned: HashSet<&str> = timeline
            .items
            .iter()
            .skip(start)
            .take(items.len())
            .filter(|row| field(row, "sourceThreadId") == field(&target.thread, "id"))
            .filter_map(|row| field(&row["item"], "runId"))
            .collect();
        // A read past the end of an item's text shows the agent nothing to acknowledge.
        let read_past_end = input.text_offset.unwrap_or(0) > 0
            && items
                .iter()
                .all(|item| item["text"].as_str().is_none_or(str::is_empty));
        if let Some(parent) = &parent
            && scope.thread.is_some()
            && !read_past_end
        {
            let parent_id = text_of(&parent.thread, "id");
            let task_ids = direct_child_task_ids(&target, &returned);
            let subagents = self.load_tasks(parent_id, &task_ids).await?;
            let children =
                direct_app_owned_child_tasks(&parent.thread, &subagents, &target, &returned);
            for task in children {
                self.acknowledge_task_on_page(scope, parent_id, &items, task, &target, tasks)
                    .await?;
            }
        }
        let position =
            |item: Option<&Value>| item.map_or(Value::Null, |item| or_null(item, "position"));
        let next_position = position(items.last());
        let earlier_position = if timeline.has_earlier || start > 0 {
            position(items.first())
        } else {
            Value::Null
        };
        let has_more = timeline.has_more || (!newest_first && items.len() < timeline.items.len());
        Ok(json!({
            "thread": thread,
            "recentRuns": recent_runs,
            "items": items,
            "nextPosition": next_position,
            "hasMore": has_more,
            "earlierPosition": earlier_position,
        }))
    }

    /// A child's result that the page shows in full counts as read by its parent.
    async fn acknowledge_task_on_page(
        &self,
        scope: &McpInvocationScope,
        parent_id: &str,
        items: &[Value],
        task: &Value,
        target: &ThreadRecords,
        tasks: &dyn AcknowledgeTaskRead,
    ) -> Result<()> {
        let transfer = task_result_transfer(parent_id, target, task);
        let result_run = transfer
            .and_then(|transfer| field(&transfer["sourcePoint"], "runId"))
            .or_else(|| delegated_task_run(target, task).and_then(|run| field(run, "id")));
        let run_ids: Vec<&str> = result_run.into_iter().collect();
        let filter = ProjectionRecordFilter {
            message_roles: owned(&["assistant"]),
            message_run_ids: owned(&run_ids),
            turn_item_run_ids: Some(run_ids.iter().map(|id| Some((*id).to_owned())).collect()),
            turn_item_types: owned(SUBAGENT_RESULT_TURN_ITEM_TYPES),
            ..ProjectionRecordFilter::default()
        };
        let fields = [
            ProjectionRecordField::Messages,
            ProjectionRecordField::TurnItems,
        ];
        let id = text_of(&target.thread, "id");
        let records = self
            .threads
            .get_thread_records(id, &fields, filter)
            .await
            .map_err(|error| orchestration_error(&error))?;
        let mut shown = target.clone();
        shown.messages = records.messages;
        shown.turn_items = records.turn_items;
        if page_includes_terminal_task_result(parent_id, items, task, &shown)? {
            tasks.acknowledge(scope, text_of(task, "id")).await?;
        }
        Ok(())
    }
}
