//! What the service calls outside its own file, as small traits named after the TypeScript methods.

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_store::active_threads::ActiveThread;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use super::OrchestratorV2DispatchResult;
use crate::command_receipt_store::{
    self, CommandReceiptStoreV2Error, CommandReceiptStoreV2Shape, CommandReceiptV2,
};
use crate::event_sink::stream::{StreamEvent, StreamInput};
use crate::event_sink::write_effect::WriteCause;
use crate::legacy_legacy_v1_thread_importer::LegacyV1ThreadImportError;
use crate::legacy_legacy_v1_thread_importer::chunks::LegacyV1ThreadImporter;
use crate::orchestrator::{OrchestratorError, OrchestratorV2};
use crate::sql_client::SqlClient;

type Answer<'a, T> = BoxFuture<'a, Result<T, OrchestratorError>>;

/// The members of `OrchestratorV2` whose answers the service works with. The others only pass
/// through, on [`OrchestratorV2`] itself.
pub trait ThreadManagementOrchestrator: Send + Sync + 'static {
    fn dispatch<'a>(&'a self, command: &'a Value) -> Answer<'a, OrchestratorV2DispatchResult>;

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> Answer<'a, ThreadRecords>;

    /// Which of these threads, or their descendants, have running or queued work.
    /// `listChildrenWithActiveWork`: one query where the orchestrator can answer it.
    fn list_children_with_active_work<'a>(
        &'a self,
        thread_ids: &'a [String],
    ) -> Answer<'a, Vec<String>> {
        Box::pin(async move {
            let mut active = Vec::new();
            for thread_id in thread_ids {
                let child = self
                    .get_thread_records(
                        thread_id,
                        &[
                            ProjectionRecordField::Runs,
                            ProjectionRecordField::Subagents,
                            ProjectionRecordField::TurnItems,
                        ],
                        ProjectionRecordFilter::default(),
                    )
                    .await?;
                if super::delegated_tasks::records_have_active_work(&child) {
                    active.push(thread_id.clone());
                }
            }
            Ok(active)
        })
    }

    fn get_thread_event_sequence<'a>(&'a self, thread_id: &'a str) -> Answer<'a, f64>;

    fn get_thread_shell<'a>(&'a self, thread_id: &'a str) -> Answer<'a, Option<Value>>;

    fn get_thread_snapshot<'a>(&'a self, thread_id: &'a str) -> Answer<'a, Value>;

    fn get_transcript_byte_floor<'a>(&'a self, thread_id: &'a str, limit: i64) -> Answer<'a, i64>;

    fn list_active_threads<'a>(
        &'a self,
        project_id: Option<&'a str>,
    ) -> Answer<'a, Vec<ActiveThread>>;

    fn list_active_thread_statuses<'a>(
        &'a self,
        project_id: Option<&'a str>,
    ) -> Answer<'a, Vec<(String, String)>>;

    fn restart_continuation_pending<'a>(&'a self, run_id: &'a str) -> BoxFuture<'a, bool>;

    /// Declined continuations emit no thread event; this still wakes waiters.
    fn await_restart_continuation<'a>(&'a self, run_id: &'a str) -> BoxFuture<'a, ()>;

    fn delegated_task_result_pending<'a>(&'a self, thread_id: &'a str) -> Answer<'a, bool>;

    fn stream_stored_events_from(
        &self,
        input: StreamInput,
    ) -> BoxStream<'static, Result<StreamEvent, OrchestratorError>>;
}

impl ThreadManagementOrchestrator for OrchestratorV2 {
    fn dispatch<'a>(&'a self, command: &'a Value) -> Answer<'a, OrchestratorV2DispatchResult> {
        Box::pin(Self::dispatch(self, command))
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> Answer<'a, ThreadRecords> {
        Box::pin(Self::get_thread_records(self, thread_id, fields, filter))
    }

    fn list_children_with_active_work<'a>(
        &'a self,
        thread_ids: &'a [String],
    ) -> Answer<'a, Vec<String>> {
        Box::pin(Self::list_children_with_active_work(self, thread_ids))
    }

    fn get_thread_event_sequence<'a>(&'a self, thread_id: &'a str) -> Answer<'a, f64> {
        Box::pin(Self::get_thread_event_sequence(self, thread_id))
    }

    fn get_thread_shell<'a>(&'a self, thread_id: &'a str) -> Answer<'a, Option<Value>> {
        Box::pin(Self::get_thread_shell(self, thread_id))
    }

    fn get_thread_snapshot<'a>(&'a self, thread_id: &'a str) -> Answer<'a, Value> {
        Box::pin(Self::get_thread_snapshot(self, thread_id))
    }

    fn get_transcript_byte_floor<'a>(&'a self, thread_id: &'a str, limit: i64) -> Answer<'a, i64> {
        Box::pin(Self::get_transcript_byte_floor(self, thread_id, limit))
    }

    fn list_active_threads<'a>(
        &'a self,
        project_id: Option<&'a str>,
    ) -> Answer<'a, Vec<ActiveThread>> {
        Box::pin(Self::list_active_threads(self, project_id))
    }

    fn list_active_thread_statuses<'a>(
        &'a self,
        project_id: Option<&'a str>,
    ) -> Answer<'a, Vec<(String, String)>> {
        Box::pin(Self::list_active_thread_statuses(self, project_id))
    }

    fn restart_continuation_pending<'a>(&'a self, run_id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(Self::restart_continuation_pending(self, run_id))
    }

    fn await_restart_continuation<'a>(&'a self, run_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(Self::await_restart_continuation(self, run_id))
    }

    fn delegated_task_result_pending<'a>(&'a self, thread_id: &'a str) -> Answer<'a, bool> {
        Box::pin(Self::delegated_task_result_pending(self, thread_id, None))
    }

    fn stream_stored_events_from(
        &self,
        input: StreamInput,
    ) -> BoxStream<'static, Result<StreamEvent, OrchestratorError>> {
        Self::stream_stored_events_from(self, input)
    }
}

/// `LegacyV1ThreadImporter.ensureTranscript`.
pub trait LegacyTranscripts: Send + Sync {
    fn ensure_transcript<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<(), LegacyV1ThreadImportError>>;
}

impl LegacyTranscripts for LegacyV1ThreadImporter {
    fn ensure_transcript<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<(), LegacyV1ThreadImportError>> {
        Box::pin(async move {
            Self::ensure_transcript(self, thread_id).await?;
            Ok(())
        })
    }
}

/// `CommandReceiptStoreV2.getByCommandId`.
pub trait ThreadCommandReceipts: Send + Sync {
    fn get_by_command_id<'a>(
        &'a self,
        command_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<CommandReceiptV2>, CommandReceiptStoreV2Error>>;
}

impl ThreadCommandReceipts for SqlClient {
    fn get_by_command_id<'a>(
        &'a self,
        command_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<CommandReceiptV2>, CommandReceiptStoreV2Error>> {
        Box::pin(self.run(move |connection| {
            command_receipt_store::layer(connection).get_by_command_id(command_id)
        }))
    }
}

/// `ThreadWorktreeRestore.restore`: recreates the thread's worktree when its folder is gone.
/// `thread` is the thread's record.
pub trait ThreadWorktreeRestore: Send + Sync {
    fn restore<'a>(&'a self, thread: &'a Value) -> BoxFuture<'a, Result<(), WriteCause>>;
}
