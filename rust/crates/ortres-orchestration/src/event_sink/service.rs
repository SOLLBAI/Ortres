#![allow(dead_code)]

//! `EventSinkV2` in `apps/server/src/orchestration-v2/EventSink.ts` (`EventSinkV2.of`): the writes of
//! [`super::write_effect`] and the reads, with the errors callers see.

use std::error::Error;
use std::future::Future;

use futures::stream::{BoxStream, StreamExt};
use serde_json::{Value, json};

use super::sql_context::SqlEventSink;
use super::stream::{self, StreamEvent, StreamInput, read_cause};
use super::write_effect::{
    CommitCommandInput, CommitCommandResult, CommitProjectCommandInput, CommitProjectCommandResult,
    CommitRejectedCommandInput, CommitRejectedProjectCommandInput, ConditionalWriteResult,
    WriteCause, WriteIfProviderThreadOwnerInput, WriteIfRunCurrentInput, WriteIfUnchangedInput,
    WriteWithEffectsInput,
};
use super::{EventSinkStreamError, EventSinkWriteError};
use crate::command_receipt_store::{
    CommandReceiptStoreV2Error, CommandReceiptV2, ProjectCommandReceiptV2,
};
use crate::effect_outbox::EffectOutboxError;
use crate::event_store::{EventStoreV2Error, OrchestrationV2StoredEvent};
use crate::provider_commit_batch::{
    AfterFn, BoxError, CanBatchFn, CommitBatchError, ProcessFn, StreamPriority,
};
use crate::turn_item_position_store::TurnItemPositionStoreError;

type Written<T> = Result<T, EventSinkWriteError>;

/// The `_tag`, fields and `message` that Node's error would carry: the sentence for the user and
/// the retry checks are read from the chain.
fn cause_value(cause: &WriteCause) -> Value {
    encoded_error(cause.as_ref())
}

fn encoded_error(cause: &(dyn Error + 'static)) -> Value {
    if let Some(error) = cause.downcast_ref::<rusqlite::Error>() {
        return ortres_store::errors::sqlite_error_cause(error);
    }
    if let Some(error) = cause.downcast_ref::<EventStoreV2Error>() {
        return read_cause(error);
    }
    if let Some(error) = cause.downcast_ref::<EffectOutboxError>()
        && let Ok(value) = serde_json::to_value(error)
    {
        return value;
    }
    if let Some(error) = cause.downcast_ref::<CommandReceiptStoreV2Error>() {
        return match error {
            CommandReceiptStoreV2Error::Write(error) => tagged(
                "CommandReceiptStoreWriteError",
                json!({ "commandId": error.command_id }),
                error.message(),
                error.cause.clone(),
            ),
            CommandReceiptStoreV2Error::Read(error) => tagged(
                "CommandReceiptStoreReadError",
                json!({ "commandId": error.command_id }),
                error.message(),
                error.cause.clone(),
            ),
        };
    }
    if let Some(error) = cause.downcast_ref::<TurnItemPositionStoreError>() {
        return tagged(
            "TurnItemPositionStoreError",
            json!({ "threadId": error.thread_id, "turnItemId": error.turn_item_id }),
            error.to_string(),
            error.cause.clone().map(|cause| json!({ "message": cause })),
        );
    }
    if let Some(error) = cause.downcast_ref::<CommitBatchError>() {
        return tagged(
            "CommitBatchError",
            json!({}),
            error.to_string(),
            Some(json!({ "message": error.cause })),
        );
    }
    let mut value = json!({ "message": cause.to_string() });
    if let Some(source) = cause.source() {
        value["cause"] = encoded_error(source);
    }
    value
}

fn tagged(tag: &str, mut fields: Value, message: String, cause: Option<Value>) -> Value {
    fields["_tag"] = Value::from(tag);
    fields["message"] = Value::from(message);
    if let Some(cause) = cause {
        fields["cause"] = cause;
    }
    fields
}

fn write_error(
    event_count: usize,
    command_id: Option<String>,
) -> impl FnOnce(WriteCause) -> EventSinkWriteError {
    move |cause| EventSinkWriteError {
        event_count: i64::try_from(event_count).unwrap_or(i64::MAX),
        command_id,
        cause: Some(cause_value(&cause)),
    }
}

impl SqlEventSink {
    /// `consumeProviderEvents`.
    pub async fn consume_provider_events(
        &self,
        source: BoxStream<'static, Result<Value, BoxError>>,
        process: ProcessFn,
        after: AfterFn,
        can_batch: CanBatchFn,
        priority: Option<StreamPriority>,
    ) -> Result<(), BoxError> {
        let coordinator = self.writes.context.coordinator();
        coordinator
            .consume(source, process, after, can_batch, priority)
            .await
    }

    /// `withProviderBatch`.
    pub async fn with_provider_batch<T>(
        &self,
        effect: impl Future<Output = Result<T, WriteCause>>,
    ) -> Result<T, WriteCause> {
        self.writes.context.with_provider_batch(effect).await
    }

    /// `write`: [`Self::write_with_effects`] without the effects.
    pub async fn write(
        &self,
        input: WriteWithEffectsInput,
    ) -> Written<Vec<OrchestrationV2StoredEvent>> {
        self.write_with_effects(WriteWithEffectsInput {
            effects: Vec::new(),
            ..input
        })
        .await
    }

    /// `writeWithEffects`.
    pub async fn write_with_effects(
        &self,
        input: WriteWithEffectsInput,
    ) -> Written<Vec<OrchestrationV2StoredEvent>> {
        let error = write_error(input.events.len(), input.command_id.clone());
        self.writes.write_effect(input).await.map_err(error)
    }

    /// `writeIfRunCurrent`.
    pub async fn write_if_run_current(
        &self,
        input: WriteIfRunCurrentInput,
    ) -> Written<ConditionalWriteResult> {
        let error = write_error(input.events.len(), input.command_id.clone());
        let written = self.writes.write_if_run_current_effect(input).await;
        written.map_err(error)
    }

    /// `writeIfProviderThreadOwner`.
    pub async fn write_if_provider_thread_owner(
        &self,
        input: WriteIfProviderThreadOwnerInput,
    ) -> Written<ConditionalWriteResult> {
        let error = write_error(input.events.len(), input.command_id.clone());
        let written = self.writes.write_if_provider_thread_owner_effect(input);
        written.await.map_err(error)
    }

    /// `writeIfProviderThreadUnchanged`.
    pub async fn write_if_provider_thread_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Written<ConditionalWriteResult> {
        let error = write_error(input.events.len(), None);
        let written = self.writes.write_if_provider_thread_unchanged_effect(input);
        written.await.map_err(error)
    }

    /// `writeIfTurnItemUnchanged`.
    pub async fn write_if_turn_item_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Written<ConditionalWriteResult> {
        let error = write_error(input.events.len(), None);
        let written = self.writes.write_if_turn_item_unchanged_effect(input);
        written.await.map_err(error)
    }

    /// `writeIfSubagentUnchanged`.
    pub async fn write_if_subagent_unchanged(
        &self,
        input: WriteIfUnchangedInput,
    ) -> Written<ConditionalWriteResult> {
        let error = write_error(input.events.len(), None);
        let written = self.writes.write_if_subagent_unchanged_effect(input);
        written.await.map_err(error)
    }

    /// `commitCommand`.
    pub async fn commit_command(&self, input: CommitCommandInput) -> Written<CommitCommandResult> {
        let error = write_error(input.events.len(), Some(input.command_id.clone()));
        self.writes
            .commit_command_effect(input)
            .await
            .map_err(error)
    }

    /// `commitRejectedCommand`.
    pub async fn commit_rejected_command(
        &self,
        input: CommitRejectedCommandInput,
    ) -> Written<CommandReceiptV2> {
        let error = write_error(0, Some(input.command_id.clone()));
        let receipt = self.writes.commit_rejected_command_effect(input).await;
        receipt.map_err(error)
    }

    /// `commitProjectCommand`.
    pub async fn commit_project_command(
        &self,
        input: CommitProjectCommandInput,
    ) -> Written<CommitProjectCommandResult> {
        let error = write_error(1, Some(input.command_id.clone()));
        let committed = self.writes.commit_project_command_effect(input).await;
        committed.map_err(error)
    }

    /// `commitRejectedProjectCommand`.
    pub async fn commit_rejected_project_command(
        &self,
        input: CommitRejectedProjectCommandInput,
    ) -> Written<ProjectCommandReceiptV2> {
        let error = write_error(0, Some(input.command_id.clone()));
        let receipt = self.writes.commit_rejected_project_command_effect(input);
        receipt.await.map_err(error)
    }

    /// `stream`: the stored events after `after_sequence`, then the live ones. It subscribes when
    /// first polled and ends after an error.
    pub fn stream(
        &self,
        input: StreamInput,
    ) -> BoxStream<'static, Result<StreamEvent, EventSinkStreamError>> {
        let (thread_id, after_sequence) = (input.thread_id.clone(), input.after_sequence);
        stream::events(self.writes.event_store.clone(), self.live.clone(), input)
            .map(move |event| {
                event.map_err(|cause| EventSinkStreamError {
                    thread_id: thread_id.clone(),
                    after_sequence,
                    cause: Some(cause),
                })
            })
            .boxed()
    }

    /// `latestSequence`.
    pub async fn latest_sequence(
        &self,
        thread_id: Option<String>,
    ) -> Result<f64, EventSinkStreamError> {
        let latest = self.writes.event_store.latest_sequence(thread_id.clone());
        latest.await.map_err(|error| EventSinkStreamError {
            thread_id,
            after_sequence: None,
            cause: Some(read_cause(&error)),
        })
    }

    /// `readByCommandId`.
    pub fn read_by_command_id(
        &self,
        command_id: String,
    ) -> BoxStream<'static, Result<OrchestrationV2StoredEvent, EventSinkStreamError>> {
        self.writes
            .event_store
            .read_by_command_id(command_id)
            .map(|event| {
                event.map_err(|error| EventSinkStreamError {
                    thread_id: None,
                    after_sequence: None,
                    cause: Some(read_cause(&error)),
                })
            })
            .boxed()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::{Arc, Mutex};

    use futures::{StreamExt, TryStreamExt};
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use super::super::test_fixture::{
        NOW, created, event, execute, provider_thread, run, sequences, sink, thread,
        writes as events,
    };
    use super::super::write_effect::UnlessInterruptRequested;
    use super::*;
    use crate::command_receipt_store::CommandReceiptV2Status;

    // EventSink.test.ts:25
    #[tokio::test]
    async fn rejects_a_planned_fork_whose_source_was_deleted_before_it_committed() {
        let sink = sink();
        sink.write(events(vec![created("source-created", "fork-source")]))
            .await
            .unwrap();
        let mut fork = thread("fork-target");
        fork["forkedFrom"] = json!({ "type": "run", "threadId": "fork-source", "runId": "run" });
        let planned = CommitCommandInput {
            command_id: "fork".to_owned(),
            thread_id: "fork-target".to_owned(),
            command_type: "thread.fork".to_owned(),
            accepted_at: NOW.to_owned(),
            events: vec![event("fork-created", "thread.created", "fork-target", fork)],
            ..Default::default()
        };
        let mut deleted = thread("fork-source");
        deleted["deletedAt"] = json!(NOW);
        let deleted = event("source-deleted", "thread.deleted", "fork-source", deleted);
        sink.write(events(vec![deleted])).await.unwrap();

        let rejected = sink.commit_command(planned.clone()).await.unwrap();
        assert_eq!(rejected.receipt.status, CommandReceiptV2Status::Rejected);
        assert!(!rejected.committed);
        let replayed = sink.commit_command(planned).await.unwrap();
        assert_eq!(replayed.receipt, rejected.receipt);
        assert!(!replayed.committed);
        let stored: i64 = lock(&sink)
            .query_row(
                "SELECT COUNT(*) FROM orchestration_v2_projection_threads
                 WHERE thread_id = 'fork-target'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, 0);
    }

    fn lock(sink: &SqlEventSink) -> std::sync::MutexGuard<'_, rusqlite::Connection> {
        sink.writes.connection.lock().unwrap()
    }

    // FoundationPersistence.test.ts:2211
    #[tokio::test]
    async fn refuses_a_run_current_write_once_an_unpaired_interrupt_request_is_stored() {
        let sink = sink();
        let (thread_id, run_id) = ("thread:guard", "run:guard");
        let mut running = run(thread_id, run_id, "running");
        running["activeAttemptId"] = json!("attempt:guard");
        sink.write(events(vec![
            created("event:guard:thread", thread_id),
            event("event:guard:run", "run.created", thread_id, running.clone()),
        ]))
        .await
        .unwrap();
        let signal = |id: &str, kind: &str| {
            let item = json!({
                "id": id, "threadId": thread_id, "runId": run_id, "nodeId": null,
                "providerThreadId": null, "providerTurnId": null, "nativeItemRef": null,
                "parentItemId": null, "ordinal": 1, "status": "completed", "title": "Interrupt",
                "startedAt": NOW, "completedAt": NOW, "updatedAt": NOW, "type": kind,
                "message": "Stopped",
            });
            events(vec![event(
                &format!("event:{id}"),
                "turn-item.updated",
                thread_id,
                item,
            )])
        };
        let complete = |suffix: &str| {
            let mut waiting = running.clone();
            waiting["status"] = json!("waiting");
            let id = format!("event:guard:waiting:{suffix}");
            sink.write_if_run_current(WriteIfRunCurrentInput {
                thread_id: thread_id.to_owned(),
                run_id: run_id.to_owned(),
                active_attempt_id: "attempt:guard".to_owned(),
                expected_status: "running".to_owned(),
                unless_interrupt_requested: Some(UnlessInterruptRequested {
                    request_id: "item:request".to_owned(),
                    result_id: "item:result".to_owned(),
                }),
                events: vec![event(&id, "run.updated", thread_id, waiting)],
                ..Default::default()
            })
        };

        sink.write(signal("item:request", "run_interrupt_request"))
            .await
            .unwrap();
        let refused = complete("refused").await.unwrap();
        assert_eq!(refused, ConditionalWriteResult::default());

        sink.write(signal("item:result", "run_interrupt_result"))
            .await
            .unwrap();
        assert!(complete("paired").await.unwrap().committed);
    }

    // FoundationPersistence.test.ts:2312
    #[tokio::test]
    async fn guards_post_terminal_provider_thread_writes_by_attempt_and_run_ordinal() {
        let sink = sink();
        let (thread_id, run_id, id) = ("thread:owner", "run:owner", "provider-thread:owner");
        let run_with = |attempt: &str, status: &str| {
            let mut run = run(thread_id, run_id, status);
            run["providerThreadId"] = json!(id);
            run["activeAttemptId"] = json!(attempt);
            run
        };
        let provider_thread_with = |ordinal: u32, status: &str, tasks: Value| {
            let mut updated = provider_thread(id, thread_id);
            updated["firstRunOrdinal"] = json!(1);
            updated["lastRunOrdinal"] = json!(ordinal);
            updated["status"] = json!(status);
            updated["pendingBackgroundTasks"] = tasks;
            updated
        };
        let task =
            |id: &str| json!([{ "taskId": id, "description": "sleep 20", "kind": "command" }]);
        let updated = |id: &str, payload: Value| {
            let mut updated = event(id, "provider-thread.updated", thread_id, payload);
            updated["driver"] = json!("codex");
            updated
        };
        let owned = |attempt: &str, event: Value| {
            sink.write_if_provider_thread_owner(WriteIfProviderThreadOwnerInput {
                provider_thread_id: id.to_owned(),
                run_id: run_id.to_owned(),
                active_attempt_id: attempt.to_owned(),
                expected_last_run_ordinal: 1,
                events: vec![event],
                ..Default::default()
            })
        };
        sink.write(events(vec![
            created("event:owner:thread", thread_id),
            event(
                "event:owner:run",
                "run.created",
                thread_id,
                run_with("first", "completed"),
            ),
            updated(
                "event:owner:provider-thread",
                provider_thread_with(1, "idle", task("bg-owner")),
            ),
        ]))
        .await
        .unwrap();

        let clear = updated(
            "event:owner:clear",
            provider_thread_with(1, "idle", json!([])),
        );
        let cleared = owned("first", clear).await.unwrap();
        assert!(cleared.committed);
        assert_eq!(cleared.stored_events.len(), 1);

        let replacement = run_with("replacement", "running");
        let replacement = event(
            "event:owner:replacement",
            "run.updated",
            thread_id,
            replacement,
        );
        sink.write(events(vec![replacement])).await.unwrap();
        let superseded = updated(
            "event:owner:superseded",
            provider_thread_with(1, "active", task("bg-superseded")),
        );
        let superseded = owned("first", superseded).await.unwrap();
        assert_eq!(superseded, ConditionalWriteResult::default());

        sink.write(events(vec![
            event(
                "event:owner:replacement-completed",
                "run.updated",
                thread_id,
                run_with("replacement", "completed"),
            ),
            updated(
                "event:owner:newer",
                provider_thread_with(2, "active", json!([])),
            ),
        ]))
        .await
        .unwrap();
        let stale = updated(
            "event:owner:stale",
            provider_thread_with(1, "idle", task("bg-owner")),
        );
        let stale = owned("replacement", stale).await.unwrap();
        assert_eq!(stale, ConditionalWriteResult::default());

        let payload: String = lock(&sink)
            .query_row(
                "SELECT payload_json FROM orchestration_v2_projection_provider_threads
                 WHERE provider_thread_id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        let payload: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(payload["lastRunOrdinal"], json!(2));
        assert_eq!(payload["status"], json!("active"));
        let tasks = payload.get("pendingBackgroundTasks");
        assert!(tasks.is_none_or(|tasks| *tasks == json!([])));
    }

    // FoundationPersistence.test.ts:1848, without the page sizes only its SQL hook sees.
    #[tokio::test]
    async fn replays_every_command_event_across_bounded_persistence_pages() {
        let sink = sink();
        let thread_id = "thread:paged";
        let insert = |command_id: Option<&str>, kind: &str, version: i64| -> f64 {
            let connection = lock(&sink);
            let ordinal: i64 = connection
                .query_row("SELECT COUNT(*) + 1 FROM orchestration_events", [], |row| {
                    row.get(0)
                })
                .unwrap();
            let payload = json!({
                "providerSessionId": format!("session:{ordinal}"), "detachedAt": NOW,
            });
            connection
                .execute(
                    "INSERT INTO orchestration_events (
                       event_id, aggregate_kind, stream_id, stream_version, event_type,
                       occurred_at, command_id, actor_kind, payload_json, metadata_json,
                       application_event_version
                     ) VALUES (?1, ?2, ?3, ?4, 'provider-session.detached', ?5, ?6, 'server',
                               ?7, '{}', ?8)",
                    rusqlite::params![
                        format!("event:paged:{ordinal}"),
                        kind,
                        thread_id,
                        ordinal,
                        NOW,
                        command_id,
                        payload.to_string(),
                        version,
                    ],
                )
                .unwrap();
            connection.last_insert_rowid() as f64
        };
        let mut expected = Vec::new();
        for index in 0..1_001 {
            expected.push(insert(Some("paged"), "thread", 2));
            if index % 2 == 0 {
                insert(Some("unrelated"), "thread", 2);
            }
            if index % 5 == 0 {
                insert(None, "thread", 2);
                insert(Some("paged"), "thread", 1);
                insert(Some("paged"), "project", 2);
            }
        }
        for _ in 0..500 {
            insert(Some("exact"), "thread", 2);
        }
        let last = *expected.last().unwrap();
        lock(&sink)
            .execute(
                "INSERT INTO orchestration_command_receipts (
                   command_id, aggregate_kind, aggregate_id, accepted_at, result_sequence, status,
                   command_type
                 ) VALUES ('paged', 'thread', ?1, ?2, ?3, 'accepted', 'thread.create')",
                rusqlite::params![thread_id, NOW, last as i64],
            )
            .unwrap();
        let read = |command_id: &str| {
            let events = sink.read_by_command_id(command_id.to_owned());
            async move { sequences(&events.try_collect::<Vec<_>>().await.unwrap()) }
        };
        assert_eq!(read("paged").await, expected);
        assert_eq!(read("exact").await.len(), 500);
        assert!(read("empty").await.is_empty());

        let retried = sink
            .commit_command(CommitCommandInput {
                command_id: "paged".to_owned(),
                thread_id: thread_id.to_owned(),
                command_type: "thread.create".to_owned(),
                accepted_at: NOW.to_owned(),
                events: vec![created("event:paged:retry", thread_id)],
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(!retried.committed);
        assert_eq!(retried.receipt.result_sequence, last as i64);
        assert_eq!(sequences(&retried.stored_events), expected);
    }

    /// A sink whose connection cannot begin a transaction, and the error every write gives.
    fn unwritable() -> (
        SqlEventSink,
        impl Fn(i64, Option<&str>) -> EventSinkWriteError,
    ) {
        let sink = sink();
        execute(&sink, "BEGIN");
        let cause = json!({
            "message": "cannot start a transaction within a transaction",
            "errcode": 1,
            "errstr": rusqlite::ffi::code_to_str(1),
        });
        let error = move |event_count, command_id: Option<&str>| EventSinkWriteError {
            event_count,
            command_id: command_id.map(str::to_owned),
            cause: Some(cause.clone()),
        };
        (sink, error)
    }

    fn two_events() -> Vec<Value> {
        vec![
            created("event:1", "thread:1"),
            created("event:2", "thread:2"),
        ]
    }

    #[tokio::test]
    async fn write_and_write_with_effects_report_their_events_and_command() {
        let (sink, error) = unwritable();
        for command_id in [None, Some("command")] {
            let input = WriteWithEffectsInput {
                command_id: command_id.map(str::to_owned),
                ..events(two_events())
            };
            let written = sink.write(input.clone()).await;
            assert_eq!(written, Err(error(2, command_id)));
            let written = sink.write_with_effects(input).await;
            assert_eq!(written, Err(error(2, command_id)));
        }
    }

    #[tokio::test]
    async fn guarded_writes_report_their_events_and_command() {
        let (sink, error) = unwritable();
        for command_id in [None, Some("command")] {
            let written = sink.write_if_run_current(WriteIfRunCurrentInput {
                command_id: command_id.map(str::to_owned),
                events: two_events(),
                ..Default::default()
            });
            assert_eq!(written.await, Err(error(2, command_id)));
            let input = WriteIfProviderThreadOwnerInput {
                command_id: command_id.map(str::to_owned),
                events: two_events(),
                ..Default::default()
            };
            let written = sink.write_if_provider_thread_owner(input).await;
            assert_eq!(written, Err(error(2, command_id)));
        }
    }

    #[tokio::test]
    async fn unchanged_writes_report_only_their_events() {
        let (sink, error) = unwritable();
        let input = |expected| WriteIfUnchangedInput {
            expected,
            events: two_events(),
        };
        let stored = provider_thread("provider-thread:1", "thread:1");
        let written = sink.write_if_provider_thread_unchanged(input(stored)).await;
        assert_eq!(written, Err(error(2, None)));

        // An `expected` that does not encode fails before the transaction, with the same shape.
        let invalid = || input(json!({ "id": "expected" }));
        let unencodable = |message: &str| {
            Err(EventSinkWriteError {
                cause: Some(json!({ "message": message })),
                ..error(2, None)
            })
        };
        let written = sink.write_if_provider_thread_unchanged(invalid()).await;
        assert_eq!(written, unencodable("Invalid provider thread."));
        let written = sink.write_if_turn_item_unchanged(invalid()).await;
        assert_eq!(written, unencodable("Invalid turn item."));
        let written = sink.write_if_subagent_unchanged(invalid()).await;
        assert_eq!(written, unencodable("Invalid subagent."));
    }

    #[tokio::test]
    async fn commits_report_their_command_and_event_count() {
        let (sink, error) = unwritable();
        let command_id = || "command".to_owned();
        let committed = sink.commit_command(CommitCommandInput {
            command_id: command_id(),
            events: two_events(),
            ..Default::default()
        });
        assert_eq!(committed.await, Err(error(2, Some("command"))));
        let committed = sink.commit_project_command(CommitProjectCommandInput {
            command_id: command_id(),
            ..Default::default()
        });
        assert_eq!(committed.await, Err(error(1, Some("command"))));
        let rejected = sink.commit_rejected_command(CommitRejectedCommandInput {
            command_id: command_id(),
            ..Default::default()
        });
        assert_eq!(rejected.await, Err(error(0, Some("command"))));
        let rejected = CommitRejectedProjectCommandInput {
            command_id: command_id(),
            ..Default::default()
        };
        let rejected = sink.commit_rejected_project_command(rejected).await;
        assert_eq!(rejected, Err(error(0, Some("command"))));
    }

    #[tokio::test]
    async fn a_failed_provider_batch_reports_the_events_it_counted() {
        let (sink, error) = unwritable();
        let failed = sink.with_provider_batch(async { Ok(()) }).await;
        let failed = failed.unwrap_err().downcast::<EventSinkWriteError>();
        assert_eq!(*failed.unwrap(), error(0, None));
    }

    #[tokio::test]
    async fn reads_report_their_thread_and_cursor() {
        let sink = sink();
        execute(&sink, "DROP TABLE orchestration_events");
        let thread_id = || Some("thread:1".to_owned());
        let shape = |error: EventSinkStreamError| {
            let tag = error.cause.unwrap()["_tag"].clone();
            assert_eq!(tag, json!("EventStoreReadEventsError"));
            (error.thread_id, error.after_sequence)
        };
        for id in [None, thread_id()] {
            let error = sink.latest_sequence(id.clone()).await.unwrap_err();
            assert_eq!(shape(error), (id, None));
        }
        let read = sink.read_by_command_id("command".to_owned());
        let error = read.try_collect::<Vec<_>>().await.unwrap_err();
        assert_eq!(shape(error), (None, None));
        for bounded in [false, true] {
            for (thread_id, after_sequence) in [(None, None), (thread_id(), Some(3.0))] {
                let stream = sink.stream(StreamInput {
                    thread_id: thread_id.clone(),
                    after_sequence,
                    bounded,
                    ..Default::default()
                });
                let mut results: Vec<_> = stream.collect().await;
                assert_eq!(results.len(), 1);
                let error = results.remove(0).unwrap_err();
                assert_eq!(shape(error), (thread_id, after_sequence));
            }
        }
    }

    #[tokio::test]
    async fn consumes_provider_events_until_after_says_to_stop() {
        let sink = sink();
        let processed = Arc::new(Mutex::new(Vec::new()));
        let (events, stops) = (processed.clone(), processed.clone());
        let source = [1, 2, 3].map(|id| Ok(json!({ "type": "turn.started", "id": id })));
        sink.consume_provider_events(
            futures::stream::iter(source).boxed(),
            Arc::new(move |event| {
                events.lock().unwrap().push(event["id"].clone());
                Box::pin(async { Ok(()) })
            }),
            Arc::new(move || {
                let stop = stops.lock().unwrap().len() == 2;
                Box::pin(async move { Ok(stop) })
            }),
            Arc::new(|| Box::pin(async { Ok(true) })),
            None,
        )
        .await
        .unwrap();
        assert_eq!(*processed.lock().unwrap(), [json!(1), json!(2)]);
    }

    #[test]
    fn a_write_cause_keeps_the_tag_and_the_nested_cause() {
        let error: WriteCause = Box::new(CommandReceiptStoreV2Error::Read(
            crate::command_receipt_store::CommandReceiptStoreReadError {
                command_id: "command".to_owned(),
                cause: Some(json!({ "message": "disk is full" })),
            },
        ));
        assert_eq!(
            cause_value(&error),
            json!({
                "_tag": "CommandReceiptStoreReadError",
                "commandId": "command",
                "message": "Failed to read orchestration V2 command receipt command.",
                "cause": { "message": "disk is full" },
            })
        );
    }
}
