//! What the recovery calls outside this module, as small traits named after the TypeScript methods.

use std::collections::HashMap;

use futures::future::BoxFuture;
use ortres_store::control_reads::ProjectionStoreV2Error;
use ortres_store::recovery_thread_ids::RecoveryKind;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use crate::event_sink::EventSinkWriteError;
use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::write_effect::{CommitCommandInput, WriteCause, WriteWithEffectsInput};

/// The reads of `ProjectionStoreV2`. Inside [`RecoveryEvents::with_provider_batch`] they see what
/// the batch wrote.
pub trait RecoveryProjections: Send + Sync {
    /// `include` and `exclude` are project ids.
    fn get_recovery_thread_ids(
        &self,
        kind: RecoveryKind,
        include: Option<Vec<String>>,
        exclude: Option<Vec<String>>,
    ) -> BoxFuture<'_, Result<Vec<String>, ProjectionStoreV2Error>>;

    fn get_runtime_recovery_projection<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<ThreadRecords, ProjectionStoreV2Error>>;

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ProjectionStoreV2Error>>;

    fn get_messages_by_id<'a>(
        &'a self,
        thread_id: &'a str,
        message_ids: Vec<String>,
    ) -> BoxFuture<'a, Result<HashMap<String, Value>, ProjectionStoreV2Error>>;
}

/// The writes of `EventSinkV2`.
pub trait RecoveryEvents: Send + Sync {
    /// Returns `cancelledEffectCount`.
    fn commit_command(
        &self,
        input: CommitCommandInput,
    ) -> BoxFuture<'_, Result<usize, EventSinkWriteError>>;

    fn write_with_effects(
        &self,
        input: WriteWithEffectsInput,
    ) -> BoxFuture<'_, Result<(), EventSinkWriteError>>;

    /// One transaction around `work`, undone when `work` fails.
    fn with_provider_batch<'a>(
        &'a self,
        work: BoxFuture<'a, Result<(), WriteCause>>,
    ) -> BoxFuture<'a, Result<(), WriteCause>>;
}

impl RecoveryEvents for SqlEventSink {
    fn commit_command(
        &self,
        input: CommitCommandInput,
    ) -> BoxFuture<'_, Result<usize, EventSinkWriteError>> {
        Box::pin(async move {
            let committed = SqlEventSink::commit_command(self, input).await?;
            Ok(committed.cancelled_effect_count)
        })
    }

    fn write_with_effects(
        &self,
        input: WriteWithEffectsInput,
    ) -> BoxFuture<'_, Result<(), EventSinkWriteError>> {
        Box::pin(async move {
            SqlEventSink::write_with_effects(self, input)
                .await
                .map(|_| ())
        })
    }

    fn with_provider_batch<'a>(
        &'a self,
        work: BoxFuture<'a, Result<(), WriteCause>>,
    ) -> BoxFuture<'a, Result<(), WriteCause>> {
        Box::pin(SqlEventSink::with_provider_batch(self, work))
    }
}
