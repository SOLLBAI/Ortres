//! The background work that a released process took along: its roster, tool calls and subagents, and
//! the note that wakes the run that waited for them.

use std::collections::HashSet;

use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use super::errors::Cause;
use super::live_sessions::LiveSessionEntry;
use super::manager::Manager;
use super::release_records::released_thread_ids;
use super::{ACTIVE_TURN_ITEM_STATUSES, LOST_WORK_ITEM_TYPES, ProviderSessionReleaseReason};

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
                let names = |names: &[&str]| Some(names.iter().map(|&name| name.into()).collect());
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
        let _ = released;
        todo!("X198: write_released_roster_events")
    }

    /// `writeReleasedToolCallEvents`
    pub(super) async fn write_released_tool_call_events(
        &self,
        released: &ReleasedProviderThread,
        released_at: i64,
    ) -> Result<(), Cause> {
        let _ = (released, released_at);
        todo!("X198: write_released_tool_call_events")
    }

    /// `writeReleasedSubagentEvents`
    pub(super) async fn write_released_subagent_events(
        &self,
        released: &ReleasedProviderThread,
        released_at: i64,
    ) -> Result<(), Cause> {
        let _ = (released, released_at);
        todo!("X198: write_released_subagent_events")
    }

    /// `writeReleasedWorkNote`
    pub(super) async fn write_released_work_note(
        &self,
        released: ReleasedWork<'_>,
    ) -> Result<(), Cause> {
        if released.lost_tasks.is_empty() && released.lost_items.is_empty() {
            return Ok(());
        }
        todo!("X198: write_released_work_note")
    }
}
