//! What the recovery calls outside this module, as small traits named after the TypeScript methods,
//! and the database behind them.

use std::collections::HashMap;

use futures::future::BoxFuture;
use ortres_store::control_reads::runtime_recovery::get_runtime_recovery_projection;
use ortres_store::control_reads::single_records::get_messages_by_id;
use ortres_store::control_reads::{ControlReadError, ProjectionStoreV2Error, ReadCause};
use ortres_store::recovery_thread_ids::{RecoveryKind, get_recovery_thread_ids};
use ortres_store::thread_records::records::{ThreadRecords, get_thread_records};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use crate::effect_outbox::sql::SqlEffectOutbox;
use crate::effect_outbox::{EffectOutboxError, EffectOutboxV2Shape, PendingOrchestrationEffectV2};
use crate::event_sink::EventSinkWriteError;
use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::write_effect::{CommitCommandInput, WriteCause, WriteWithEffectsInput};
use crate::orchestrator::projection_store::SHELL;
use crate::sql_client::SqlClient;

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

    /// `get_thread_records` cannot stand in for this: it finds sessions by their binding only, and
    /// would leave a live one that the thread detached.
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

impl RecoveryProjections for SqlClient {
    fn get_recovery_thread_ids(
        &self,
        kind: RecoveryKind,
        include: Option<Vec<String>>,
        exclude: Option<Vec<String>>,
    ) -> BoxFuture<'_, Result<Vec<String>, ProjectionStoreV2Error>> {
        Box::pin(async move {
            let ids = self.read(|connection| {
                get_recovery_thread_ids(connection, kind, include.as_deref(), exclude.as_deref())
            });
            ids.await
                .ok_or_else(|| ControlReadError::read(SHELL, ReadCause::Deferred).into())
        })
    }

    fn get_runtime_recovery_projection<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<ThreadRecords, ProjectionStoreV2Error>> {
        Box::pin(async move {
            let projection =
                self.read(|connection| get_runtime_recovery_projection(connection, thread_id));
            Ok(projection.await?)
        })
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ProjectionStoreV2Error>> {
        Box::pin(async move {
            let records =
                self.read(|connection| get_thread_records(connection, thread_id, fields, &filter));
            Ok(records.await?)
        })
    }

    fn get_messages_by_id<'a>(
        &'a self,
        thread_id: &'a str,
        message_ids: Vec<String>,
    ) -> BoxFuture<'a, Result<HashMap<String, Value>, ProjectionStoreV2Error>> {
        Box::pin(async move {
            let messages =
                self.read(|connection| get_messages_by_id(connection, thread_id, &message_ids));
            Ok(messages.await?)
        })
    }
}

/// `EffectOutboxV2`, and a write that Node does not have, for a thread that a pass skipped.
pub trait RecoveryOutbox: EffectOutboxV2Shape {
    /// Puts the settled effect with the id of `effect` back in line as `effect`.
    fn reopen_settled(
        &self,
        effect: PendingOrchestrationEffectV2,
    ) -> BoxFuture<'_, Result<(), EffectOutboxError>>;
}

impl RecoveryOutbox for SqlEffectOutbox {
    fn reopen_settled(
        &self,
        effect: PendingOrchestrationEffectV2,
    ) -> BoxFuture<'_, Result<(), EffectOutboxError>> {
        Box::pin(self.reopen_settled_effect(effect))
    }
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
