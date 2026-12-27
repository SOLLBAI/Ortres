//! The members that only hand their call to the orchestrator, most of them after hydrating an
//! imported v1 transcript.

use std::collections::HashMap;

use futures::StreamExt;
use futures::stream::{self, BoxStream};
use ortres_store::active_shell_index::ShellIndexEntry;
use ortres_store::checkpoint_context::CheckpointContext;
use ortres_store::older_settled;
use ortres_store::shell_thread_rows::ShellRowOptions;
use ortres_store::thread_history_page::HistoryWorkMode;
use ortres_store::thread_projection_window::{SnapshotWindowOptions, ThreadSnapshotWindow};
use ortres_store::timeline_page::{TimelinePage, TimelinePageOptions};
use serde_json::{Value, json};

use super::ThreadManagement;
use crate::event_sink::stream::{StreamEvent, StreamInput};
use crate::orchestrator::{CancelDelegatedTaskInput, OrchestratorError, OrchestratorV2};
use crate::thread_find::{OrchestrationV2SearchThreadInput, OrchestrationV2SearchThreadResult};

type SearchFrame = Result<OrchestrationV2SearchThreadResult, OrchestratorError>;

impl ThreadManagement<OrchestratorV2> {
    fn orchestrator(&self) -> &OrchestratorV2 {
        &self.services.orchestrator
    }

    /// `searchThreadStream`.
    pub fn search_thread_stream(
        &self,
        input: OrchestrationV2SearchThreadInput,
    ) -> BoxStream<'_, SearchFrame> {
        let opened = async move {
            match self.ensure_projection_transcript(&input.thread_id).await {
                Ok(()) => self.orchestrator().search_thread_stream(input),
                Err(error) => stream::iter([Err(error)]).boxed(),
            }
        };
        stream::once(opened).flatten().boxed()
    }

    /// `searchThread`.
    pub async fn search_thread(&self, input: OrchestrationV2SearchThreadInput) -> SearchFrame {
        self.ensure_projection_transcript(&input.thread_id).await?;
        self.orchestrator().search_thread(input).await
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
        self.ensure_projection_transcript(thread_id).await?;
        self.orchestrator()
            .get_thread_history_page(
                thread_id,
                cursor,
                through_entry_id,
                conversation_only,
                work_mode,
            )
            .await
    }

    /// `getTimelinePage`.
    pub async fn get_timeline_page(
        &self,
        thread_id: &str,
        options: &TimelinePageOptions,
    ) -> Result<TimelinePage, OrchestratorError> {
        self.ensure_projection_transcript(thread_id).await?;
        self.orchestrator()
            .get_timeline_page(thread_id, options)
            .await
    }

    /// `getMessageCount`.
    pub async fn get_message_count(&self, thread_id: &str) -> Result<i64, OrchestratorError> {
        self.ensure_projection_transcript(thread_id).await?;
        self.orchestrator().get_message_count(thread_id).await
    }

    /// `getRunCount`.
    pub async fn get_run_count(&self, thread_id: &str) -> Result<i64, OrchestratorError> {
        self.ensure_projection_transcript(thread_id).await?;
        self.orchestrator().get_run_count(thread_id).await
    }

    /// `getMessagesById`.
    pub async fn get_messages_by_id(
        &self,
        thread_id: &str,
        message_ids: &[String],
    ) -> Result<HashMap<String, Value>, OrchestratorError> {
        self.ensure_projection_transcript(thread_id).await?;
        self.orchestrator()
            .get_messages_by_id(thread_id, message_ids)
            .await
    }

    /// `getTurnItem`: `{ item }`, where a missing item is `null`.
    pub async fn get_turn_item(
        &self,
        thread_id: &str,
        item_id: &str,
    ) -> Result<Value, OrchestratorError> {
        self.ensure_projection_transcript(thread_id).await?;
        let item = self
            .orchestrator()
            .get_turn_item(thread_id, item_id)
            .await?;
        Ok(json!({ "item": item.map(|item| (self.services.project_turn_item_for_detail)(item)) }))
    }

    /// `getThreadProjection`.
    pub async fn get_thread_projection(&self, thread_id: &str) -> Result<Value, OrchestratorError> {
        self.ensure_projection_transcript(thread_id).await?;
        self.orchestrator().get_thread_projection(thread_id).await
    }

    /// `getCheckpointContext`.
    pub async fn get_checkpoint_context(
        &self,
        thread_id: &str,
    ) -> Result<CheckpointContext, OrchestratorError> {
        self.ensure_projection_transcript(thread_id).await?;
        self.orchestrator().get_checkpoint_context(thread_id).await
    }

    /// `getThreadSnapshotWindow`.
    pub async fn get_thread_snapshot_window(
        &self,
        thread_id: &str,
        options: &SnapshotWindowOptions,
    ) -> Result<ThreadSnapshotWindow, OrchestratorError> {
        self.ensure_projection_transcript(thread_id).await?;
        self.orchestrator()
            .get_thread_snapshot_window(thread_id, options)
            .await
    }

    /// `listAppOwnedChildThreadIds`.
    pub async fn list_app_owned_child_thread_ids(
        &self,
        thread_id: &str,
    ) -> Result<Vec<String>, OrchestratorError> {
        self.ensure_projection_transcript(thread_id).await?;
        self.orchestrator()
            .list_app_owned_child_thread_ids(thread_id)
            .await
    }

    /// `getAgentAwarenessSnapshot`.
    pub async fn get_agent_awareness_snapshot(
        &self,
        thread_id: Option<&str>,
    ) -> Result<Value, OrchestratorError> {
        self.orchestrator()
            .get_agent_awareness_snapshot(thread_id)
            .await
    }

    /// `getShellSnapshot`.
    pub async fn get_shell_snapshot(
        &self,
        options: &ShellRowOptions,
    ) -> Result<Value, OrchestratorError> {
        self.orchestrator().get_shell_snapshot(options).await
    }

    /// `readShellSnapshot`: the result decodes the rows after the connection is free again.
    pub async fn read_shell_snapshot(
        &self,
        options: &ShellRowOptions,
    ) -> Result<impl FnOnce() -> Result<Value, OrchestratorError> + use<>, OrchestratorError> {
        self.orchestrator().read_shell_snapshot(options).await
    }

    /// `listActiveSubagentThreadIds`.
    pub async fn list_active_subagent_thread_ids(&self) -> Result<Vec<String>, OrchestratorError> {
        self.orchestrator().list_active_subagent_thread_ids().await
    }

    /// `countThreads`.
    pub async fn count_threads(&self) -> Result<i64, OrchestratorError> {
        self.orchestrator().count_threads().await
    }

    /// `listActiveShellIndex`.
    pub async fn list_active_shell_index(&self) -> Result<Vec<ShellIndexEntry>, OrchestratorError> {
        self.orchestrator().list_active_shell_index().await
    }

    /// `listOlderSettledThreads`.
    pub async fn list_older_settled_threads(
        &self,
        query: &older_settled::Query,
    ) -> Result<older_settled::Listing, OrchestratorError> {
        self.orchestrator().list_older_settled_threads(query).await
    }

    /// `getThreadShell`.
    pub async fn get_thread_shell(
        &self,
        thread_id: &str,
    ) -> Result<Option<Value>, OrchestratorError> {
        self.orchestrator().get_thread_shell(thread_id).await
    }

    /// `getThreadTitles`: `{ threadId: title }`.
    pub async fn get_thread_titles(
        &self,
        thread_ids: &[String],
    ) -> Result<Value, OrchestratorError> {
        self.orchestrator().get_thread_titles(thread_ids).await
    }

    /// `getThreadLinkMetadata`: `{ threadId: { title, projectId } }`.
    pub async fn get_thread_link_metadata(
        &self,
        thread_ids: &[String],
    ) -> Result<Value, OrchestratorError> {
        self.orchestrator()
            .get_thread_link_metadata(thread_ids)
            .await
    }

    /// `getThreadEventSequence`.
    pub async fn get_thread_event_sequence(
        &self,
        thread_id: &str,
    ) -> Result<f64, OrchestratorError> {
        self.orchestrator()
            .get_thread_event_sequence(thread_id)
            .await
    }

    /// `recoverDelegatedTask`.
    pub async fn recover_delegated_task(
        &self,
        thread_id: &str,
        source_run_id: Option<&str>,
        completed_run_id: Option<&str>,
    ) -> Result<(), OrchestratorError> {
        self.orchestrator()
            .recover_delegated_task(thread_id, source_run_id, completed_run_id)
            .await
    }

    /// `cancelDelegatedTask`.
    pub async fn cancel_delegated_task(
        &self,
        input: CancelDelegatedTaskInput<'_>,
    ) -> Result<(), OrchestratorError> {
        self.orchestrator().cancel_delegated_task(input).await
    }

    /// `delegatedTaskResultPending`.
    pub async fn delegated_task_result_pending(
        &self,
        child_thread_id: &str,
        task_id: Option<&str>,
    ) -> Result<bool, OrchestratorError> {
        self.orchestrator()
            .delegated_task_result_pending(child_thread_id, task_id)
            .await
    }

    /// `streamStoredEvents`.
    pub fn stream_stored_events(
        &self,
    ) -> BoxStream<'static, Result<StreamEvent, OrchestratorError>> {
        self.orchestrator().stream_stored_events()
    }

    /// `streamStoredEventsFrom`.
    pub fn stream_stored_events_from(
        &self,
        input: StreamInput,
    ) -> BoxStream<'static, Result<StreamEvent, OrchestratorError>> {
        self.orchestrator().stream_stored_events_from(input)
    }

    /// `streamDomainEvents`.
    pub fn stream_domain_events(&self) -> BoxStream<'static, Result<Value, OrchestratorError>> {
        self.orchestrator().stream_domain_events()
    }
}
