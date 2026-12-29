//! Tells the user of a thread that recovery skipped, in the thread itself: with a `system_notice`
//! on its turn, as `ProviderRuntimeRecoveryService.ts` tells of a turn that a restart cut. Node
//! skips no thread, so the text is new.

use ortres_provider::provider_core::server_id_allocator::{allocate, derive};
use ortres_store::payload_scalars::format_iso_millis;
use rusqlite::{Connection, OptionalExtension as _};
use serde_json::{Value, json};

use super::RuntimeStores;
use crate::event_sink::write_effect::WriteWithEffectsInput;

const MESSAGE: &str = "This thread could not be recovered after the server restarted. Its last \
    turn may still show as running, but nothing is running. Restart the server to try again.";

/// The run that still shows as running, else the last one that a user sees. The payloads stay
/// unread: one of them can be why the thread was skipped.
fn run_to_tell(connection: &Connection, thread_id: &str) -> rusqlite::Result<Option<String>> {
    connection
        .query_row(
            "SELECT run_id FROM orchestration_v2_projection_runs
             WHERE thread_id = ?1
             ORDER BY CASE
               WHEN status IN ('preparing', 'starting', 'running', 'waiting') THEN 0
               WHEN status = 'queued' THEN 2
               ELSE 1
             END, ordinal DESC
             LIMIT 1",
            [thread_id],
            |row| row.get(0),
        )
        .optional()
}

/// Its id is the same after each start, so a thread that stays broken has one notice.
fn notice(thread_id: &str, run_id: &str, now: &str) -> Value {
    json!({
        "id": allocate::event(allocate::EventInput {
            thread_id: Some(thread_id),
            ..allocate::EventInput::default()
        }),
        "type": "turn-item.updated",
        "threadId": thread_id,
        "runId": run_id,
        "occurredAt": now,
        "payload": {
            "id": derive::run_signal_turn_item(run_id, "server-recovery-skipped"),
            "threadId": thread_id,
            "runId": run_id,
            "nodeId": null,
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            // The event sink allocates the real position, after the run's existing items.
            "ordinal": 0,
            "status": "completed",
            "title": "Thread not recovered",
            "startedAt": now,
            "completedAt": now,
            "updatedAt": now,
            "type": "system_notice",
            "message": MESSAGE,
        },
    })
}

impl RuntimeStores {
    /// A thread that cannot take its notice either is only named in the log.
    pub(super) async fn tell_of_skipped(&self, thread_ids: &[String]) {
        for thread_id in thread_ids {
            let found = self
                .sql
                .read(|connection| run_to_tell(connection, thread_id));
            let run_id = match found.await {
                Ok(Some(run_id)) => run_id,
                Ok(None) => continue,
                Err(error) => {
                    tracing::error!(thread_id, %error, "Could not find the turn of a skipped thread");
                    continue;
                }
            };
            let now = format_iso_millis(self.clock.now());
            let written = self.event_sink.write(WriteWithEffectsInput {
                events: vec![notice(thread_id, &run_id, &now)],
                ..WriteWithEffectsInput::default()
            });
            if let Err(error) = written.await {
                tracing::error!(thread_id, %error, "Could not tell the user of a skipped thread");
            }
        }
    }
}
