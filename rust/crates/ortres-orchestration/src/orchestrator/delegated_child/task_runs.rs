//! The records of a child as [`crate::restart_background_note`] reads them.

use std::collections::HashSet;

use serde::de::DeserializeOwned;

use crate::orchestrator::prelude::*;
use crate::restart_background_note::{self as note, ConversationMessageRef, ProviderThreadRef};

fn decoded<T: DeserializeOwned>(thread_id: &str, row: &Value) -> Dispatched<T> {
    serde_json::from_value(row.clone()).map_err(projection_error(thread_id))
}

/// `delegatedTaskRuns`.
pub(crate) fn delegated_task_runs(
    child: &ThreadRecords,
    task_id: &str,
) -> Dispatched<Vec<note::Run>> {
    let runs = child.runs.iter().map(restart_background_note_run);
    let runs: Vec<note::Run> = runs.collect::<Result<_, _>>()?;
    let messages = child.messages.iter().map(|message| ConversationMessageRef {
        run_id: text(message, "runId").map(str::to_owned),
        delegated_completion: message.get("delegatedCompletion").map(|completion| {
            note::MessageDelegatedCompletion {
                parent_run_id: required(completion, "parentRunId").to_owned(),
            }
        }),
    });
    let messages: Vec<ConversationMessageRef> = messages.collect();
    let owned = note::delegated_task_runs(&runs, &messages, task_id);
    Ok(owned.into_iter().cloned().collect())
}

/// `delegatedTaskAwaitsWork`. A cancelled task does not wait for the background work its cancel is
/// stopping.
pub(crate) fn awaits_work(
    child: &ThreadRecords,
    runs: &[note::Run],
    is_cancelled: bool,
) -> Dispatched<bool> {
    let child_id = required(&child.thread, "id");
    let run_ids: HashSet<&str> = runs.iter().map(|run| run.id.as_str()).collect();
    let is_of_task =
        |row: &&Value| text(row, "runId").is_some_and(|run_id| run_ids.contains(run_id));
    let subagents = child.subagents.iter().filter(is_of_task);
    let subagents = subagents.map(|task| decoded(child_id, task));
    let subagents: Vec<note::Subagent> = subagents.collect::<Result<_, _>>()?;
    let mut provider_threads = Vec::new();
    if !is_cancelled {
        for thread in &child.provider_threads {
            let tasks = list(thread, "pendingBackgroundTasks").iter();
            let tasks = tasks.filter(is_of_task).map(|task| decoded(child_id, task));
            provider_threads.push(ProviderThreadRef {
                pending_background_tasks: Some(tasks.collect::<Result<_, _>>()?),
            });
        }
    }
    Ok(note::delegated_task_awaits_work(
        runs,
        &subagents,
        &provider_threads,
    ))
}

/// `runOutcome`.
pub(crate) fn run_outcome(run: &Value) -> Dispatched<String> {
    Ok(note::run_outcome(&restart_background_note_run(run)?))
}
