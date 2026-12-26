//! The background work that a released process took along: its roster, tool calls and subagents, and
//! the note that wakes the run that waited for them.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;

use ortres_provider::provider_core::server_subagent_projection::result_of_run::{
    end_orphaned_native_subagent, end_runless_root_turns,
};
use ortres_shared::orchestration_timing::{is_orchestration_v2_work_active, parse_time_ms};
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_records::{
    OmitSettledSubagents, ProjectionRecordField, ProjectionRecordFilter,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::errors::Cause;
use super::live_sessions::LiveSessionEntry;
use super::manager::Manager;
use super::release_records::{allocate_event_id, released_thread_ids};
use super::{
    ACTIVE_TURN_ITEM_STATUSES, LOST_TURN_ITEM_STATUSES, LOST_WORK_ITEM_TYPES,
    ProviderSessionReleaseReason, RELEASED_TOOL_CALL_TYPES,
};
use crate::effect_outbox::{OrchestrationEffectRequestV2, PendingOrchestrationEffectV2};
use crate::event_sink::write_effect::{WriteIfUnchangedInput, WriteWithEffectsInput};
use crate::provider_event_ingestor::normalize::with;
use crate::restart_background_note::{
    PendingBackgroundTask, Run, RunProviderThreadRef, TurnItem, Work, awaiting_provider_thread_id,
    cancelled_roster_task_work, cancelled_turn_item_work, latest_started_run,
    merge_restart_cancelled_background_work,
};
use crate::run_execution_service::RunExecutionCause;

/// `ReleasedProviderThread`
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ReleasedProviderThread {
    pub(super) thread_id: String,
    pub(super) provider_session_id: String,
    pub(super) provider_thread_id: String,
    pub(super) driver: String,
    pub(super) task_ids: HashSet<String>,
    /// Pending background tasks.
    pub(super) lost_tasks: Vec<Value>,
    /// Turn items.
    pub(super) lost_items: Vec<Value>,
}

impl ReleasedProviderThread {
    pub(super) fn work(&self) -> ReleasedWork<'_> {
        ReleasedWork {
            thread_id: &self.thread_id,
            provider_session_id: &self.provider_session_id,
            provider_thread_id: &self.provider_thread_id,
            lost_tasks: &self.lost_tasks,
            lost_items: &self.lost_items,
        }
    }
}

/// The open subagents of `writeReleasedSubagentEvents`, with the items read beside them.
struct CutOffSubagents {
    subagents: Vec<Value>,
    turn_items: Vec<Value>,
}

/// An absent or `null` time reads as the next one, as `??` does.
fn started_at_ms(record: &Value) -> Option<i64> {
    let started = record["startedAt"].as_str();
    started
        .or_else(|| record["updatedAt"].as_str())
        .and_then(parse_time_ms)
}

fn is_active(record: &Value) -> bool {
    (record["status"].as_str()).is_some_and(is_orchestration_v2_work_active)
}

fn names(names: &[&str]) -> Option<Vec<String>> {
    Some(names.iter().map(|&name| name.to_owned()).collect())
}

fn decode<T: DeserializeOwned>(value: &Value) -> Result<T, Cause> {
    T::deserialize(value).map_err(|error| {
        RunExecutionCause(json!({ "_tag": "SchemaError", "message": error.to_string() }))
    })
}

/// An event about `record`, without the ids it has none of.
fn scoped_event(
    event_type: &str,
    released: &ReleasedProviderThread,
    record: &Value,
    node_key: &str,
    now: &str,
    payload: Value,
) -> Value {
    let mut event = json!({
        "id": allocate_event_id(&released.thread_id, &released.provider_session_id),
        "type": event_type,
        "threadId": released.thread_id,
    });
    for (key, id) in [("runId", &record["runId"]), ("nodeId", &record[node_key])] {
        if !id.is_null() {
            event[key] = id.clone();
        }
    }
    event["driver"] = json!(released.driver);
    event["occurredAt"] = json!(now);
    event["payload"] = payload;
    event
}

/// The input of `writeReleasedWorkNote`.
#[derive(Debug, Clone, Copy)]
pub(super) struct ReleasedWork<'a> {
    pub(super) thread_id: &'a str,
    pub(super) provider_session_id: &'a str,
    pub(super) provider_thread_id: &'a str,
    pub(super) lost_tasks: &'a [Value],
    pub(super) lost_items: &'a [Value],
}

impl Manager {
    /// `readReleasedProviderThreads`: read as soon as the session leaves the live map, before a
    /// replacement reports its own tasks. Keeps `OpenCode`'s background work: its background
    /// subagents share a server and can outlive the session. A failed read is logged and answers
    /// nothing.
    pub(super) async fn read_released_provider_threads(
        &self,
        entry: &LiveSessionEntry,
        reason: ProviderSessionReleaseReason,
        detached_thread_id: Option<&str>,
    ) -> Vec<ReleasedProviderThread> {
        let ends_with_process =
            (entry.runtime).with(|runtime| runtime.background_tasks_end_with_process());
        if reason == ProviderSessionReleaseReason::ServerShutdown
            || ends_with_process.flatten() != Some(true)
        {
            return Vec::new();
        }
        match self.read_lost_work(entry, reason, detached_thread_id).await {
            Ok(released) => released,
            Err(cause) => {
                tracing::warn!(
                    provider_session_id = entry.runtime.provider_session_id,
                    ?cause,
                    "orchestration-v2.provider-session-release-roster-read-failed"
                );
                Vec::new()
            }
        }
    }

    async fn read_lost_work(
        &self,
        entry: &LiveSessionEntry,
        reason: ProviderSessionReleaseReason,
        detached_thread_id: Option<&str>,
    ) -> Result<Vec<ReleasedProviderThread>, Cause> {
        let provider_session_id = &entry.runtime.provider_session_id;
        let failed = reason == ProviderSessionReleaseReason::RuntimeError;
        let mut released = Vec::new();
        for thread_id in released_thread_ids(entry, detached_thread_id) {
            let fields = [ProjectionRecordField::ProviderThreads];
            let everything = ProjectionRecordFilter::default();
            let projection = self
                .get_thread_records(&thread_id, &fields, &everything)
                .await?;
            let mut session_threads = projection.provider_threads;
            session_threads.retain(|provider_thread| {
                provider_thread["providerSessionId"] == provider_session_id.as_str()
            });
            // Read before subscribers fail: a run's consumer may end this work first.
            let open_items = if failed && !session_threads.is_empty() {
                let lost_work = ProjectionRecordFilter {
                    turn_item_types: names(&LOST_WORK_ITEM_TYPES),
                    turn_item_statuses: names(&ACTIVE_TURN_ITEM_STATUSES),
                    ..ProjectionRecordFilter::default()
                };
                let fields = [ProjectionRecordField::TurnItems];
                let records = self
                    .get_thread_records(&thread_id, &fields, &lost_work)
                    .await?;
                records.turn_items
            } else {
                Vec::new()
            };
            for provider_thread in session_threads {
                let text = |key: &str| provider_thread[key].as_str().unwrap_or_default().to_owned();
                let tasks = provider_thread["pendingBackgroundTasks"].as_array();
                let tasks = tasks.map(Vec::as_slice).unwrap_or_default();
                let task_ids = tasks.iter().filter_map(|task| task["taskId"].as_str());
                let note_lost_work = failed && provider_thread["ownerNodeId"].is_null();
                let mut lost_items = Vec::new();
                if note_lost_work {
                    lost_items.clone_from(&open_items);
                    lost_items.retain(|item| {
                        item["providerThreadId"] == provider_thread["id"]
                            && (item["type"] != "subagent" || item["origin"] == "provider_native")
                    });
                }
                released.push(ReleasedProviderThread {
                    thread_id: thread_id.clone(),
                    provider_session_id: provider_session_id.clone(),
                    provider_thread_id: text("id"),
                    driver: text("driver"),
                    task_ids: task_ids.map(str::to_owned).collect(),
                    lost_tasks: if note_lost_work {
                        tasks.to_vec()
                    } else {
                        Vec::new()
                    },
                    lost_items,
                });
            }
        }
        Ok(released)
    }

    /// `writeReleasedRosterEvents`: dead processes cannot report task endings; stale rosters keep
    /// threads Waiting.
    pub(super) async fn write_released_roster_events(
        &self,
        released: &ReleasedProviderThread,
    ) -> Result<(), Cause> {
        if released.task_ids.is_empty() {
            return Ok(());
        }
        let thread_id = &released.thread_id;
        for _ in 0..3 {
            let fields = [ProjectionRecordField::ProviderThreads];
            let everything = ProjectionRecordFilter::default();
            let projection = self
                .get_thread_records(thread_id, &fields, &everything)
                .await?;
            let provider_thread = (projection.provider_threads.into_iter())
                .find(|candidate| candidate["id"] == released.provider_thread_id.as_str());
            let Some(provider_thread) = provider_thread else {
                return Ok(());
            };
            let tasks = provider_thread["pendingBackgroundTasks"].as_array();
            let tasks = tasks.map(Vec::as_slice).unwrap_or_default();
            let mut remaining = tasks.to_vec();
            remaining.retain(|task| {
                let task_id = task["taskId"].as_str();
                !task_id.is_some_and(|task_id| released.task_ids.contains(task_id))
            });
            if remaining.len() == tasks.len() {
                return Ok(());
            }
            let now = format_iso_millis(self.now());
            let payload = with(
                provider_thread.clone(),
                [
                    ("pendingBackgroundTasks", json!(remaining)),
                    ("updatedAt", json!(now)),
                ],
            );
            let event = json!({
                "id": allocate_event_id(thread_id, &released.provider_session_id),
                "type": "provider-thread.updated",
                "threadId": thread_id,
                "driver": provider_thread["driver"],
                "providerInstanceId": provider_thread["providerInstanceId"],
                "occurredAt": now,
                "payload": payload,
            });
            let input = WriteIfUnchangedInput {
                expected: provider_thread,
                events: vec![event],
            };
            let sink = &self.services.event_sink;
            if sink
                .write_if_provider_thread_unchanged(input)
                .await?
                .committed
            {
                return Ok(());
            }
        }
        tracing::warn!(
            provider_session_id = released.provider_session_id,
            provider_thread_id = released.provider_thread_id,
            "orchestration-v2.provider-session-release-roster-conflict"
        );
        Ok(())
    }

    /// `writeReleasedToolCallEvents`: tool calls the dead process started never report an end
    /// either, and run finalization keeps them open for a late result. Items started after the
    /// release belong to a replacement session.
    pub(super) async fn write_released_tool_call_events(
        &self,
        released: &ReleasedProviderThread,
        released_at: i64,
    ) -> Result<(), Cause> {
        // One write per item: a late completion from the dead session's queued events rejects
        // only the interrupt of its own item, and that item then is no longer open. Read again
        // after each pass: queued events can also store more cut-off items.
        let mut pending = self.read_cut_off_tool_calls(released, released_at).await?;
        for _ in 0..3 {
            if pending.is_empty() {
                break;
            }
            let node_ids = pending.iter().filter_map(|item| item["nodeId"].as_str());
            let of_items = ProjectionRecordFilter {
                node_ids: Some(node_ids.map(str::to_owned).collect()),
                ..ProjectionRecordFilter::default()
            };
            let fields = [ProjectionRecordField::Nodes];
            let records = self
                .get_thread_records(&released.thread_id, &fields, &of_items)
                .await?;
            for item in pending {
                let now = format_iso_millis(self.now());
                let node = (records.nodes.iter()).find(|node| node["id"] == item["nodeId"]);
                let mut events = Vec::new();
                if let Some(node) = node
                    && is_active(node)
                {
                    let ended = [
                        ("status", json!("interrupted")),
                        ("completedAt", json!(now)),
                    ];
                    let payload = with(node.clone(), ended);
                    let event_type = "node.updated";
                    events.push(scoped_event(
                        event_type, released, node, "id", &now, payload,
                    ));
                }
                let payload = with(
                    item.clone(),
                    [
                        ("status", json!("interrupted")),
                        ("completedAt", json!(now)),
                        ("updatedAt", json!(now)),
                    ],
                );
                let event_type = "turn-item.updated";
                events.push(scoped_event(
                    event_type, released, &item, "nodeId", &now, payload,
                ));
                let input = WriteIfUnchangedInput {
                    expected: item,
                    events,
                };
                (self.services.event_sink)
                    .write_if_turn_item_unchanged(input)
                    .await?;
            }
            pending = self.read_cut_off_tool_calls(released, released_at).await?;
        }
        if !pending.is_empty() {
            tracing::warn!(
                provider_session_id = released.provider_session_id,
                provider_thread_id = released.provider_thread_id,
                open_tool_calls = pending.len(),
                "orchestration-v2.provider-session-release-tool-call-conflict"
            );
        }
        Ok(())
    }

    /// `readCutOff` of `writeReleasedToolCallEvents`
    async fn read_cut_off_tool_calls(
        &self,
        released: &ReleasedProviderThread,
        released_at: i64,
    ) -> Result<Vec<Value>, Cause> {
        let open_calls = ProjectionRecordFilter {
            turn_item_types: names(&RELEASED_TOOL_CALL_TYPES),
            turn_item_statuses: names(&ACTIVE_TURN_ITEM_STATUSES),
            ..ProjectionRecordFilter::default()
        };
        let fields = [ProjectionRecordField::TurnItems];
        let projection = self
            .get_thread_records(&released.thread_id, &fields, &open_calls)
            .await?;
        let mut items = projection.turn_items;
        items.retain(|item| {
            item["providerThreadId"] == released.provider_thread_id.as_str()
                && started_at_ms(item).is_some_and(|started_at| started_at <= released_at)
        });
        Ok(items)
    }

    /// `writeReleasedSubagentEvents`: background native subagents die with the process too, often
    /// after their run completed, so run finalization does not end them. One started or resumed
    /// after the release belongs to a replacement session.
    pub(super) async fn write_released_subagent_events(
        &self,
        released: &ReleasedProviderThread,
        released_at: i64,
    ) -> Result<(), Cause> {
        let thread_id = &released.thread_id;
        let allocate =
            || Ok::<_, Infallible>(allocate_event_id(thread_id, &released.provider_session_id));
        let mut pending = self.read_cut_off_subagents(released, released_at).await?;
        for _ in 0..3 {
            if pending.subagents.is_empty() {
                break;
            }
            let node_ids =
                (pending.subagents.iter()).filter_map(|subagent| subagent["id"].as_str());
            let of_subagents = ProjectionRecordFilter {
                node_ids: Some(node_ids.map(str::to_owned).collect()),
                ..ProjectionRecordFilter::default()
            };
            let fields = [ProjectionRecordField::Nodes];
            let records = self
                .get_thread_records(thread_id, &fields, &of_subagents)
                .await?;
            let projection = json!({
                "subagents": pending.subagents,
                "turnItems": pending.turn_items,
                "nodes": records.nodes,
            });
            for subagent in pending.subagents {
                let now = format_iso_millis(self.now());
                let id = subagent["id"].as_str().unwrap_or_default();
                let Ok(mut events) = end_orphaned_native_subagent(
                    &projection,
                    id,
                    "interrupted",
                    None,
                    None,
                    &now,
                    &[],
                    allocate,
                );
                if let Some(child_thread_id) = subagent["childThreadId"].as_str() {
                    let runless = ProjectionRecordFilter {
                        turn_item_run_ids: Some(vec![None]),
                        turn_item_statuses: names(&ACTIVE_TURN_ITEM_STATUSES),
                        ..ProjectionRecordFilter::default()
                    };
                    let fields = [
                        ProjectionRecordField::Nodes,
                        ProjectionRecordField::ProviderTurns,
                        ProjectionRecordField::TurnItems,
                    ];
                    let child = self
                        .get_thread_records(child_thread_id, &fields, &runless)
                        .await;
                    let child = match child {
                        Ok(child) => Some(child),
                        Err(cause) if cause.0["_tag"] == "ProjectionStoreThreadNotFoundError" => {
                            None
                        }
                        Err(cause) => return Err(cause),
                    };
                    if let Some(child) = child {
                        let child = json!({
                            "nodes": child.nodes,
                            "providerTurns": child.provider_turns,
                            "turnItems": child.turn_items,
                        });
                        let instance = subagent["providerInstanceId"].as_str().unwrap_or_default();
                        let Ok(ended) = end_runless_root_turns(
                            child_thread_id,
                            instance,
                            &child,
                            "interrupted",
                            None,
                            &now,
                            &events,
                            allocate,
                        );
                        events.extend(ended);
                    }
                }
                // A late update from the dead session's queued events or a resume rejects only
                // this write.
                let input = WriteIfUnchangedInput {
                    expected: subagent,
                    events,
                };
                (self.services.event_sink)
                    .write_if_subagent_unchanged(input)
                    .await?;
            }
            pending = self.read_cut_off_subagents(released, released_at).await?;
        }
        if !pending.subagents.is_empty() {
            tracing::warn!(
                provider_session_id = released.provider_session_id,
                provider_thread_id = released.provider_thread_id,
                open_subagents = pending.subagents.len(),
                "orchestration-v2.provider-session-release-subagent-conflict"
            );
        }
        Ok(())
    }

    /// `readCutOff` of `writeReleasedSubagentEvents`
    async fn read_cut_off_subagents(
        &self,
        released: &ReleasedProviderThread,
        released_at: i64,
    ) -> Result<CutOffSubagents, Cause> {
        let open = ProjectionRecordFilter {
            omit_settled_subagents: Some(OmitSettledSubagents::All),
            turn_item_types: names(&["subagent"]),
            turn_item_statuses: names(&ACTIVE_TURN_ITEM_STATUSES),
            ..ProjectionRecordFilter::default()
        };
        let fields = [
            ProjectionRecordField::Subagents,
            ProjectionRecordField::TurnItems,
        ];
        let projection = self
            .get_thread_records(&released.thread_id, &fields, &open)
            .await?;
        let turn_items = projection.turn_items;
        let mut subagents = projection.subagents;
        subagents.retain(|subagent| {
            if subagent["origin"] != "provider_native"
                || subagent["driver"] != released.driver.as_str()
                || !is_active(subagent)
                || started_at_ms(subagent).is_some_and(|started_at| started_at > released_at)
            {
                return false;
            }
            // Record and item are written together; a record without a live item lost its end.
            let item = turn_items.iter().find(|candidate| {
                candidate["type"] == "subagent" && candidate["subagentId"] == subagent["id"]
            });
            item.is_none_or(|item| item["providerThreadId"] == released.provider_thread_id.as_str())
        });
        Ok(CutOffSubagents {
            subagents,
            turn_items,
        })
    }

    /// `writeReleasedWorkNote`: like restart recovery, an unexpected exit records the work it
    /// cancelled on the run that started it and wakes that run, so the agent restarts awaited work
    /// instead of waiting on it.
    pub(super) async fn write_released_work_note(
        &self,
        released: ReleasedWork<'_>,
    ) -> Result<(), Cause> {
        if released.lost_tasks.is_empty() && released.lost_items.is_empty() {
            return Ok(());
        }
        let thread_id = released.thread_id;
        let ended = ProjectionRecordFilter {
            turn_item_types: names(&LOST_WORK_ITEM_TYPES),
            turn_item_statuses: names(&LOST_TURN_ITEM_STATUSES),
            ..ProjectionRecordFilter::default()
        };
        let fields = [
            ProjectionRecordField::Runs,
            ProjectionRecordField::TurnItems,
        ];
        let records = self.get_thread_records(thread_id, &fields, &ended).await?;
        let runs: Vec<Run> = records.runs.iter().map(decode).collect::<Result<_, _>>()?;
        let run_threads: Vec<RunProviderThreadRef> = (runs.iter())
            .map(|run| RunProviderThreadRef {
                id: run.id.clone(),
                provider_thread_id: run.provider_thread_id.clone(),
            })
            .collect();
        // Either this release or the run's consumer ended it; a late completion means it
        // finished.
        let lost_item_ids: HashSet<&str> = (released.lost_items.iter())
            .filter_map(|item| item["id"].as_str())
            .collect();
        let mut lost: Vec<(String, Work)> = Vec::new();
        for task in released.lost_tasks {
            let task: PendingBackgroundTask = decode(task)?;
            let work = cancelled_roster_task_work(&task);
            lost.push((released.provider_thread_id.to_owned(), work));
        }
        for item in &records.turn_items {
            let item: TurnItem = decode(item)?;
            if !lost_item_ids.contains(item.id()) {
                continue;
            }
            let work = cancelled_turn_item_work(&item, None);
            let provider_thread_id = awaiting_provider_thread_id(&item, &run_threads);
            if let (Some(work), Some(provider_thread_id)) = (work, provider_thread_id) {
                lost.push((provider_thread_id.to_owned(), work));
            }
        }
        // In the order each run is first met, as a `Map` keeps it.
        let mut work_by_run: Vec<(&Run, Vec<Work>)> = Vec::new();
        let mut index_by_run: HashMap<&str, usize> = HashMap::new();
        for (provider_thread_id, work) in lost {
            let Some(run) = latest_started_run(&runs, Some(&provider_thread_id)) else {
                continue;
            };
            let index = *index_by_run.entry(&run.id).or_insert_with(|| {
                work_by_run.push((run, Vec::new()));
                work_by_run.len() - 1
            });
            work_by_run[index].1.push(work);
        }
        if work_by_run.is_empty() {
            return Ok(());
        }
        let now = format_iso_millis(self.now());
        let mut input = WriteWithEffectsInput::default();
        for (run, work) in work_by_run {
            let stored = records
                .runs
                .iter()
                .find(|stored| stored["id"] == run.id.as_str());
            let provider_instance_id = stored.map(|stored| stored["providerInstanceId"].clone());
            let current = run.restart_cancelled_background_work.as_deref();
            let merged =
                merge_restart_cancelled_background_work(current.unwrap_or_default(), &work);
            input.events.push(json!({
                "id": allocate_event_id(thread_id, released.provider_session_id),
                "type": "run.background-work-cancelled",
                "threadId": thread_id,
                "runId": run.id,
                "providerInstanceId": provider_instance_id,
                "occurredAt": now,
                "payload": { "runId": run.id, "restartCancelledBackgroundWork": merged },
            }));
            input.effects.push(PendingOrchestrationEffectV2 {
                id: format!("effect:restart-continuation:{}", run.id),
                command_id: format!("command:provider-exit-continuation:{}", run.id),
                thread_id: thread_id.to_owned(),
                request: OrchestrationEffectRequestV2::ProviderRuntimeContinue {
                    source_run_id: run.id.clone(),
                    process_loss_count: None,
                    cause: Some("provider_exit".to_owned()),
                },
                available_at: None,
            });
        }
        self.services.event_sink.write_with_effects(input).await?;
        Ok(())
    }
}
