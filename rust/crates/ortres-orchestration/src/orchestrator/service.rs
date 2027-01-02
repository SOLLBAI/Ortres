//! `OrchestratorV2`: what the rest of the server calls.

use std::collections::HashMap;
use std::sync::Arc;

use futures::StreamExt;
use futures::stream::{self, BoxStream};
use ortres_store::active_shell_index::{self, ShellIndexEntry};
use ortres_store::active_threads::{self, ActiveThread};
use ortres_store::checkpoint_context::{CheckpointContext, get_checkpoint_context};
use ortres_store::control_reads::{
    ControlReadError, ReadCause, control_read_error, single_records,
};
use ortres_store::older_settled;
use ortres_store::pull_request_thread_snapshot::get_pull_request_snapshot;
use ortres_store::run_checks;
use ortres_store::shell_snapshot::{
    get_agent_awareness_snapshot, read_listed_statuses, read_shell_snapshot,
};
use ortres_store::shell_thread_rows::{ShellLocation, ShellRowOptions};
use ortres_store::thread_history_page::{
    HistoryWorkMode, ThreadHistoryPageRead, ThreadHistoryPageRequest, get_thread_history_page,
};
use ortres_store::thread_projection::{ThreadProjectionRead, read_thread_projection};
use ortres_store::thread_projection_window::{
    SnapshotWindowOptions, ThreadSnapshotWindow, ThreadSnapshotWindowRead,
    get_thread_snapshot_window,
};
use ortres_store::thread_titles::{link_metadata_answer, titles_answer};
use ortres_store::timeline_page::{
    TimelinePage, TimelinePageOptions, TimelinePageRead, get_timeline_page,
};
use rusqlite::Connection;

use super::prelude::*;
use super::projection_store::{Read, SHELL};
use super::reactions::{self, Reactions};
use super::services::OrchestratorServices;
use crate::effect_outbox::EffectOutboxV2Shape;
use crate::event_sink::EventSinkStreamError;
use crate::event_sink::stream::{StreamEvent, StreamInput};
use crate::thread_find::{OrchestrationV2SearchThreadInput, OrchestrationV2SearchThreadResult};

/// The input of `autoArmLimitRecovery`.
#[derive(Debug, Clone, PartialEq)]
pub struct AutoArmLimitRecovery {
    pub command_id: String,
    pub thread_id: String,
    /// `OrchestrationV2LimitRecoveryUpdate`.
    pub limit_recovery: Value,
}

/// The input of `cancelDelegatedTask`.
pub struct CancelDelegatedTaskInput<'a> {
    pub parent_thread_id: &'a str,
    pub task_id: &'a str,
    /// The child's `thread.stop`.
    pub command: &'a Value,
    pub stop_descendants: StopDescendants<'a>,
}

/// `OrchestratorV2`. Its reactions to stored events end when it is dropped.
pub struct OrchestratorV2 {
    pub(super) orchestrator: Arc<Orchestrator>,
    pub(super) reactions: Reactions,
}

/// The error of a read that some stored rows do not allow.
fn unreadable(thread_id: &str, cause: ReadCause) -> ControlReadError {
    ControlReadError::read(thread_id, cause)
}

/// `layer`. The reactions start with the events that are stored after this read.
pub async fn layer(services: OrchestratorServices) -> Result<OrchestratorV2, EventSinkStreamError> {
    let orchestrator = Arc::new(Orchestrator::new(services));
    let reactions = reactions::start(&orchestrator).await?;
    Ok(OrchestratorV2 {
        orchestrator,
        reactions,
    })
}

// Not here yet (#2753), because `ortres-store` has no read for them: `getCheckpointContext`,
// `getThreadTitles`, `getThreadLinkMetadata`, `listOlderSettledThreads`, `listActiveThreads`,
// `listActiveShellIndex`, `getPullRequestSnapshot`, `getAgentAwarenessSnapshot` and
// `readShellSnapshot`.
impl OrchestratorV2 {
    /// `resumeQueuedRuns`: how many threads started one.
    pub async fn resume_queued_runs(&self) -> Result<i64, OrchestratorError> {
        self.orchestrator.resume_queued_runs().await
    }

    /// `recoverDelegatedTasks`.
    pub async fn recover_delegated_tasks(&self) -> Result<(), OrchestratorError> {
        self.orchestrator.recover_delegated_tasks().await
    }

    /// `recoverDelegatedTask`.
    pub async fn recover_delegated_task(
        &self,
        thread_id: &str,
        source_run_id: Option<&str>,
        completed_run_id: Option<&str>,
    ) -> Result<(), OrchestratorError> {
        self.orchestrator
            .recover_delegated_task(
                thread_id,
                RecoverDelegatedTask {
                    source_run_id,
                    completed_run_id,
                },
            )
            .await
    }

    /// `cancelDelegatedTask`. Commits cancellation with the child's Stop after descendants accept
    /// stopping.
    pub async fn cancel_delegated_task(
        &self,
        input: CancelDelegatedTaskInput<'_>,
    ) -> Result<(), OrchestratorError> {
        self.orchestrator
            .cancel_delegated_task(CancelDelegatedTask {
                parent_thread_id: input.parent_thread_id,
                task_id: input.task_id,
                command: input.command,
                stop_descendants: input.stop_descendants,
            })
            .await
    }

    /// `delegatedTaskResultPending`.
    pub async fn delegated_task_result_pending(
        &self,
        child_thread_id: &str,
        task_id: Option<&str>,
    ) -> Result<bool, OrchestratorError> {
        self.orchestrator
            .delegated_task_result_pending(child_thread_id, task_id)
            .await
    }

    /// `restartContinuationPending`.
    pub async fn restart_continuation_pending(&self, run_id: &str) -> bool {
        self.orchestrator
            .awaits_restart_continuation(run_id)
            .await
            .unwrap_or(false)
    }

    /// `awaitRestartContinuation`. Declined continuations emit no thread event; this still wakes
    /// waiters.
    pub async fn await_restart_continuation(&self, run_id: &str) {
        let outbox = &self.orchestrator.services.event_sink.effect_outbox;
        let _ = outbox
            .await_settled(format!("effect:restart-continuation:{run_id}"))
            .await;
    }

    /// `dispatch`: runs an `OrchestrationV2ServerCommand` once.
    pub async fn dispatch(
        &self,
        command: &Value,
    ) -> Result<OrchestratorV2DispatchResult, OrchestratorError> {
        self.orchestrator.dispatch_with_receipt(command).await
    }

    /// `autoArmLimitRecovery`.
    pub async fn auto_arm_limit_recovery(
        &self,
        input: &AutoArmLimitRecovery,
    ) -> Result<(), OrchestratorError> {
        let orchestrator = &self.orchestrator;
        let thread_id = input.thread_id.as_str();
        let arm = async {
            let thread = orchestrator
                .projection_store
                .get_thread(thread_id)
                .await
                .map_err(projection_error(thread_id))?;
            // Stop or an explicit recovery choice can commit after the sweep reads its candidate.
            let (current, wanted) = (&thread["limitRecovery"], &input.limit_recovery);
            if !current.is_null()
                && current["runId"] == wanted["runId"]
                && current["resetAt"] == wanted["resetAt"]
            {
                return Ok(());
            }
            let mut command = json!({
                "type": "thread.metadata.update",
                "commandId": input.command_id,
                "threadId": thread_id,
                "limitRecovery": wanted,
            });
            // A Stop that reached the run before its limit failure landed had nothing to disarm.
            if orchestrator
                .stop_reached_run(&command, thread_id, required(wanted, "runId"))
                .await?
            {
                command["limitRecovery"] =
                    spread(wanted, json!({"autoResume": false, "snooze": false}));
            }
            orchestrator
                .dispatch_with_receipt_effect(&command, &[], None)
                .await?;
            Ok(())
        };
        orchestrator.with_thread_lock(thread_id, arm).await
    }

    /// `searchThreadStream`: at most two frames, the first match and then the counted result.
    pub fn search_thread_stream(
        &self,
        input: OrchestrationV2SearchThreadInput,
    ) -> BoxStream<'static, Result<OrchestrationV2SearchThreadResult, OrchestratorError>> {
        let thread_id = input.thread_id.clone();
        let thread_find = &self.orchestrator.services.thread_find;
        thread_find
            .search_thread_stream(input)
            .map(move |frame| frame.map_err(projection_error(&thread_id)))
            .boxed()
    }

    /// `searchThread`.
    pub async fn search_thread(
        &self,
        input: OrchestrationV2SearchThreadInput,
    ) -> Result<OrchestrationV2SearchThreadResult, OrchestratorError> {
        let thread_id = input.thread_id.clone();
        let thread_find = &self.orchestrator.services.thread_find;
        let found = thread_find.search_thread(input).await;
        found.map_err(projection_error(&thread_id))
    }

    /// `getThreadHistoryPage`.
    pub async fn get_thread_history_page(
        &self,
        thread_id: &str,
        cursor: &str,
        through_entry_id: Option<&str>,
        conversation_only: bool,
        work_mode: Option<HistoryWorkMode>,
    ) -> Result<Value, OrchestratorError> {
        let request = ThreadHistoryPageRequest {
            thread_id,
            cursor,
            through_entry_id,
            conversation_only,
            work_mode,
        };
        let page = self
            .orchestrator
            .projection_store
            .read(|connection| get_thread_history_page(connection, &request))
            .await
            .map_err(control_read_error(thread_id))
            .and_then(|page| match page {
                ThreadHistoryPageRead::Page(page) => Ok(page),
                ThreadHistoryPageRead::ThreadNotFound(id) => {
                    Err(ControlReadError::thread_not_found(&id))
                }
                ThreadHistoryPageRead::ReadError(id) => Err(unreadable(&id, ReadCause::Rejected)),
                ThreadHistoryPageRead::HandBack => Err(unreadable(thread_id, ReadCause::HandBack)),
            });
        page.map_err(projection_error(thread_id))
    }

    /// `getTimelinePage`.
    pub async fn get_timeline_page(
        &self,
        thread_id: &str,
        options: &TimelinePageOptions,
    ) -> Result<TimelinePage, OrchestratorError> {
        let page = self
            .orchestrator
            .projection_store
            .read(|connection| get_timeline_page(connection, thread_id, options))
            .await
            .map_err(control_read_error(thread_id))
            .and_then(|page| match page {
                TimelinePageRead::Page(page) => Ok(page),
                TimelinePageRead::ThreadNotFound(id) => {
                    Err(ControlReadError::thread_not_found(&id))
                }
                TimelinePageRead::ReadError(id) => Err(unreadable(&id, ReadCause::Rejected)),
                TimelinePageRead::HandBack => Err(unreadable(thread_id, ReadCause::HandBack)),
            });
        page.map_err(projection_error(thread_id))
    }

    /// `getMessageCount`.
    pub async fn get_message_count(&self, thread_id: &str) -> Result<i64, OrchestratorError> {
        let store = &self.orchestrator.projection_store;
        let count = store.get_message_count(thread_id).await;
        count.map_err(projection_error(thread_id))
    }

    /// `getRunCount`.
    pub async fn get_run_count(&self, thread_id: &str) -> Result<i64, OrchestratorError> {
        let store = &self.orchestrator.projection_store;
        let count = store.get_run_count(thread_id).await;
        count.map_err(projection_error(thread_id))
    }

    /// `getMessagesById`.
    pub async fn get_messages_by_id(
        &self,
        thread_id: &str,
        message_ids: &[String],
    ) -> Result<HashMap<String, Value>, OrchestratorError> {
        let store = &self.orchestrator.projection_store;
        let messages = store.get_messages_by_id(thread_id, message_ids).await;
        messages.map_err(projection_error(thread_id))
    }

    /// `getTranscriptByteFloor`.
    pub async fn get_transcript_byte_floor(
        &self,
        thread_id: &str,
        limit: i64,
    ) -> Result<i64, OrchestratorError> {
        self.orchestrator
            .projection_store
            .read(|connection| run_checks::transcript_byte_floor(connection, thread_id, limit))
            .await
            .ok_or_else(|| unreadable(thread_id, ReadCause::HandBack))
            .map_err(projection_error(thread_id))
    }

    /// `getTurnItem`.
    pub async fn get_turn_item(
        &self,
        thread_id: &str,
        item_id: &str,
    ) -> Result<Option<Value>, OrchestratorError> {
        let store = &self.orchestrator.projection_store;
        let item = store.get_turn_item(thread_id, item_id).await;
        item.map_err(projection_error(thread_id))
    }

    /// `getThreadRecords`.
    pub async fn get_thread_records(
        &self,
        thread_id: &str,
        fields: &[ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> Result<ThreadRecords, OrchestratorError> {
        let store = &self.orchestrator.projection_store;
        let records = store.get_thread_records(thread_id, fields, filter).await;
        records.map_err(projection_error(thread_id))
    }

    /// Which of these threads, or their descendants, have running or queued work, in one query.
    pub async fn list_children_with_active_work(
        &self,
        thread_ids: &[String],
    ) -> Result<Vec<String>, OrchestratorError> {
        if thread_ids.is_empty() {
            return Ok(Vec::new());
        }
        let store = &self.orchestrator.projection_store;
        store
            .list_children_with_active_work(thread_ids)
            .await
            .map_err(projection_error(
                thread_ids
                    .first()
                    .map(String::as_str)
                    .unwrap_or("thread:shell"),
            ))
    }

    /// `listAppOwnedChildThreadIds`.
    pub async fn list_app_owned_child_thread_ids(
        &self,
        thread_id: &str,
    ) -> Result<Vec<String>, OrchestratorError> {
        let store = &self.orchestrator.projection_store;
        let children = store.list_app_owned_child_thread_ids(thread_id).await;
        children.map_err(projection_error(thread_id))
    }

    /// `getThreadProjection`.
    pub async fn get_thread_projection(&self, thread_id: &str) -> Result<Value, OrchestratorError> {
        let projection = self
            .orchestrator
            .projection_store
            .read(|connection| read_thread_projection(connection, thread_id))
            .await
            .map_err(control_read_error(thread_id))
            .and_then(|projection| match projection {
                ThreadProjectionRead::Projection(projection) => Ok(projection),
                ThreadProjectionRead::ThreadNotFound(id) => {
                    Err(ControlReadError::thread_not_found(&id))
                }
                ThreadProjectionRead::ReadError(id) => Err(unreadable(&id, ReadCause::Rejected)),
                ThreadProjectionRead::HandBack => Err(unreadable(thread_id, ReadCause::HandBack)),
            });
        projection.map_err(projection_error(thread_id))
    }

    /// `getCheckpointContext`.
    pub async fn get_checkpoint_context(
        &self,
        thread_id: &str,
    ) -> Result<CheckpointContext, OrchestratorError> {
        self.orchestrator
            .projection_store
            .read(|connection| get_checkpoint_context(connection, thread_id))
            .await
            .map_err(projection_error(thread_id))
    }

    /// `getThreadSnapshot`: `{ schemaVersion, snapshotSequence, projection }`.
    pub async fn get_thread_snapshot(&self, thread_id: &str) -> Result<Value, OrchestratorError> {
        self.orchestrator
            .projection_store
            .read(|connection| single_records::get_thread_snapshot(connection, thread_id))
            .await
            .map_err(projection_error(thread_id))
    }

    /// `getThreadSnapshotWindow`.
    pub async fn get_thread_snapshot_window(
        &self,
        thread_id: &str,
        options: &SnapshotWindowOptions,
    ) -> Result<ThreadSnapshotWindow, OrchestratorError> {
        let options = SnapshotWindowOptions {
            by_value: true,
            ..options.clone()
        };
        let snapshot = self
            .orchestrator
            .projection_store
            .read(|connection| get_thread_snapshot_window(connection, thread_id, &options))
            .await
            .map_err(control_read_error(thread_id))
            .and_then(|snapshot| match snapshot {
                ThreadSnapshotWindowRead::Snapshot(snapshot) => Ok(snapshot),
                ThreadSnapshotWindowRead::ThreadNotFound(id) => {
                    Err(ControlReadError::thread_not_found(&id))
                }
                ThreadSnapshotWindowRead::ReadError(id) => {
                    Err(unreadable(&id, ReadCause::Rejected))
                }
                ThreadSnapshotWindowRead::HandBack => {
                    Err(unreadable(thread_id, ReadCause::HandBack))
                }
            });
        snapshot.map_err(projection_error(thread_id))
    }

    /// `getPullRequestSnapshot`.
    pub async fn get_pull_request_snapshot(
        &self,
        thread_id: Option<&str>,
        unsettled_only: bool,
    ) -> Result<Value, OrchestratorError> {
        let hosts = self.orchestrator.services.change_request_hosts.as_ref();
        self.shell_rows(|connection| {
            get_pull_request_snapshot(connection, thread_id, unsettled_only, hosts)
        })
        .await
    }

    /// `getAgentAwarenessSnapshot`.
    pub async fn get_agent_awareness_snapshot(
        &self,
        thread_id: Option<&str>,
    ) -> Result<Value, OrchestratorError> {
        self.shell_rows(|connection| get_agent_awareness_snapshot(connection, thread_id))
            .await
    }

    /// `getShellSnapshot`.
    pub async fn get_shell_snapshot(
        &self,
        options: &ShellRowOptions,
    ) -> Result<Value, OrchestratorError> {
        self.read_shell_snapshot(options).await?()
    }

    /// `listActiveSubagentThreadIds`.
    pub async fn list_active_subagent_thread_ids(&self) -> Result<Vec<String>, OrchestratorError> {
        let store = &self.orchestrator.projection_store;
        shell_read(store.list_active_subagent_thread_ids().await)
    }

    /// `countThreads`.
    pub async fn count_threads(&self) -> Result<i64, OrchestratorError> {
        shell_read(self.orchestrator.projection_store.count_threads().await)
    }

    /// `listActiveShellIndex`.
    pub async fn list_active_shell_index(&self) -> Result<Vec<ShellIndexEntry>, OrchestratorError> {
        self.shell_rows(active_shell_index::list).await
    }

    /// `listActiveThreads`.
    pub async fn list_active_threads(
        &self,
        project_id: Option<&str>,
    ) -> Result<Vec<ActiveThread>, OrchestratorError> {
        self.shell_rows(|connection| active_threads::list(connection, project_id))
            .await
    }

    /// `listedThreadStatus` of every active thread, without building their shells.
    pub async fn list_active_thread_statuses(
        &self,
        project_id: Option<&str>,
    ) -> Result<Vec<(String, String)>, OrchestratorError> {
        let options = ShellRowOptions {
            location: Some(ShellLocation::Active),
            project_id: project_id.map(str::to_owned),
            ..ShellRowOptions::default()
        };
        self.shell_rows(|connection| read_listed_statuses(connection, &options))
            .await
    }

    /// `listOlderSettledThreads`.
    pub async fn list_older_settled_threads(
        &self,
        query: &older_settled::Query,
    ) -> Result<older_settled::Listing, OrchestratorError> {
        self.shell_rows(|connection| older_settled::list(connection, query))
            .await
    }

    /// `readShellSnapshot`: the result decodes the rows after the connection is free again.
    pub async fn read_shell_snapshot(
        &self,
        options: &ShellRowOptions,
    ) -> Result<impl FnOnce() -> Result<Value, OrchestratorError> + use<>, OrchestratorError> {
        let rows = self
            .shell_rows(|connection| read_shell_snapshot(connection, options))
            .await?;
        Ok(move || shell_answer(rows.by_value().decode()))
    }

    /// `getThreadShell`.
    pub async fn get_thread_shell(
        &self,
        thread_id: &str,
    ) -> Result<Option<Value>, OrchestratorError> {
        let store = &self.orchestrator.projection_store;
        let shell = store.get_thread_shell(thread_id).await;
        shell.map_err(projection_error(thread_id))
    }

    /// `findGuestShareThreadId`.
    pub async fn find_guest_share_thread_id(
        &self,
        share_id: &str,
    ) -> Result<Option<String>, OrchestratorError> {
        let store = &self.orchestrator.projection_store;
        shell_read(store.find_guest_share_thread_id(share_id).await)
    }

    /// `getThreadLinkMetadata`: `{ threadId: { title, projectId } }`.
    pub async fn get_thread_link_metadata(
        &self,
        thread_ids: &[String],
    ) -> Result<Value, OrchestratorError> {
        self.shell_rows(|connection| link_metadata_answer(connection, thread_ids))
            .await
    }

    /// `getThreadTitles`: `{ threadId: title }`.
    pub async fn get_thread_titles(
        &self,
        thread_ids: &[String],
    ) -> Result<Value, OrchestratorError> {
        self.shell_rows(|connection| titles_answer(connection, thread_ids))
            .await
    }

    /// `getThreadEventSequence`.
    pub async fn get_thread_event_sequence(
        &self,
        thread_id: &str,
    ) -> Result<f64, OrchestratorError> {
        let event_sink = &self.orchestrator.services.event_sink;
        let latest = event_sink.latest_sequence(Some(thread_id.to_owned())).await;
        latest.map_err(projection_error(thread_id))
    }

    async fn shell_rows<T>(
        &self,
        statements: impl FnOnce(&Connection) -> Option<T>,
    ) -> Result<T, OrchestratorError> {
        shell_answer(self.orchestrator.projection_store.read(statements).await)
    }

    fn stream(
        &self,
        input: StreamInput,
    ) -> BoxStream<'static, Result<StreamEvent, OrchestratorError>> {
        let events = self.orchestrator.services.event_sink.stream(input);
        events.map(|event| event.map_err(stream_error)).boxed()
    }

    /// `streamStoredEvents`: all of them, from the first.
    pub fn stream_stored_events(
        &self,
    ) -> BoxStream<'static, Result<StreamEvent, OrchestratorError>> {
        self.stream(StreamInput::default())
    }

    /// `streamStoredEventsFrom`. Events arrive projected for the wire and shared by every
    /// subscriber.
    pub fn stream_stored_events_from(
        &self,
        input: StreamInput,
    ) -> BoxStream<'static, Result<StreamEvent, OrchestratorError>> {
        self.stream(StreamInput {
            bounded: true,
            ..input
        })
    }

    /// `streamDomainEvents`: from the latest sequence, since awareness needs no historical replay.
    pub fn stream_domain_events(&self) -> BoxStream<'static, Result<Value, OrchestratorError>> {
        let event_sink = Arc::clone(&self.orchestrator.services.event_sink);
        let opened = async move {
            let latest = event_sink.latest_sequence(None).await;
            match latest {
                Err(cause) => stream::iter([Err(stream_error(cause))]).boxed(),
                Ok(latest) => event_sink
                    .stream(StreamInput {
                        after_sequence: Some(latest),
                        ..StreamInput::default()
                    })
                    .map(|stored| {
                        stored
                            .map(|stored| stored["event"].clone())
                            .map_err(stream_error)
                    })
                    .boxed(),
            }
        };
        stream::once(opened).flatten().boxed()
    }
}

/// `shellProjectionError`.
fn shell_read<T>(read: Read<T>) -> Result<T, OrchestratorError> {
    read.map_err(projection_error(SHELL))
}

/// A read of `ortres-store` that answers `None` for rows Node would reject.
fn shell_answer<T>(answer: Option<T>) -> Result<T, OrchestratorError> {
    shell_read(answer.ok_or_else(|| unreadable(SHELL, ReadCause::HandBack)))
}

fn stream_error(cause: EventSinkStreamError) -> OrchestratorError {
    OrchestratorError::DomainEventStream {
        cause: Some(cause.into()),
    }
}

#[cfg(test)]
mod tests;
