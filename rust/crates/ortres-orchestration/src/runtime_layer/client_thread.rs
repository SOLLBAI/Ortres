//! `subscribeOrchestrationV2Thread` of `apps/server/src/ws.ts`: what one client gets of a thread,
//! as `orchestration.subscribeThread` sends it.

use std::sync::{Arc, Mutex, PoisonError};

use futures::stream::{self, BoxStream};
use futures::{StreamExt as _, TryStreamExt as _};
use ortres_provider::thread_decode::encode_stream_item;
use ortres_store::orchestration_event_store::{
    AgentEventFilter, OrchestrationEventStoreError, agent_replay_stats, latest_agent_sequence,
    pruned_through_sequence, read_known_agent_events_page,
};
use ortres_store::thread_event_wire::{
    LiveBodyDeduper, project_domain_event_for_wire, thread_stream_event_item,
};
use ortres_store::thread_projection_window::{
    SnapshotWindowOptions, THREAD_HISTORY_SNAPSHOT_ROW_LIMIT as SNAPSHOT_ROWS,
};
use ortres_store::thread_projection_wire::project_thread_projection_for_wire_by_value;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::OrchestrationRuntime;
use super::client_commands::{is_name, is_sequence, orchestrator_defect};
use crate::event_sink::stream::StreamInput;
use crate::orchestrator::OrchestratorError;
use crate::sql_client::SqlClient;
use crate::thread_history_paging::compute_latest_local_turn_ordinal::build_bounded_thread_projection;
use crate::thread_history_paging::{THREAD_HISTORY_PAGE_POLICY, THREAD_HISTORY_SNAPSHOT_ROW_LIMIT};
use crate::thread_live_event_coalescer::{
    coalesce_live_updated_events, coalesce_thread_live_stream,
};
use crate::thread_management_service::ThreadManagementService;
use crate::thread_stream::{
    BuildBoundedThreadStreamSnapshotInput, DecideThreadResumeInput,
    THREAD_RESUME_MAX_REPLAY_ENCODED_BYTES, THREAD_RESUME_MAX_REPLAY_EVENTS, ThreadResumePlan,
    bounded_thread_stream_snapshot_from_wire, decide_thread_resume, dedupe_snapshot_bodies,
    is_thread_replay_raw_payload_safe, thread_replay_encoded_bytes,
};

/// The `OrchestrationV2ThreadStreamItem`s of one chunk, encoded, or the encoded
/// `OrchestrationV2GetThreadProjectionError`.
pub type ThreadItems = BoxStream<'static, Result<Vec<Value>, Value>>;

/// `OrchestrationV2SubscribeThreadInput`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadSubscription {
    pub thread_id: String,
    pub after_sequence: Option<i64>,
    pub request_completion_marker: bool,
    pub accept_bounded_snapshot: bool,
    pub accept_deferred_work: bool,
    pub accept_compact_turn_items: bool,
    pub accept_deduped_bodies: bool,
    pub accept_compact_ids: bool,
}

impl ThreadSubscription {
    /// `None` for a payload that Node's schema refuses or changes.
    pub fn read(payload: &Value) -> Option<Self> {
        if !is_name(payload.get("threadId")?)
            || payload
                .get("afterSequence")
                .is_some_and(|sequence| !is_sequence(sequence))
        {
            return None;
        }
        Self::deserialize(payload).ok()
    }
}

struct Subscriber {
    threads: Arc<ThreadManagementService>,
    sql: SqlClient,
    input: ThreadSubscription,
}

fn failed(thread_id: &str, message: String, cause: Value) -> Value {
    json!({
        "_tag": "OrchestrationV2GetThreadProjectionError",
        "threadId": thread_id,
        "message": message,
        "cause": cause,
    })
}

pub(super) fn store_defect(error: &OrchestrationEventStoreError) -> Value {
    let fields = error.to_value();
    let mut defect = json!({ "name": fields["_tag"], "message": error.to_string() });
    if let Some(cause) = fields.get("cause") {
        defect["cause"] = cause.clone();
    }
    defect
}

impl Subscriber {
    fn thread_id(&self) -> &str {
        &self.input.thread_id
    }

    fn unread(&self) -> impl Fn(OrchestratorError) -> Value + '_ {
        move |error| {
            let message = format!(
                "Failed to load orchestration V2 thread {}",
                self.thread_id()
            );
            failed(self.thread_id(), message, orchestrator_defect(&error))
        }
    }

    async fn read<T>(
        &self,
        failure: impl FnOnce(&str) -> String,
        statements: impl FnOnce(&Connection) -> Result<T, OrchestrationEventStoreError>,
    ) -> Result<T, Value> {
        let read = self.sql.read(statements).await;
        read.map_err(|error| {
            failed(
                self.thread_id(),
                failure(self.thread_id()),
                store_defect(&error),
            )
        })
    }

    async fn pruned_through(&self) -> Result<i64, Value> {
        self.read(unprepared, pruned_through_sequence).await
    }

    async fn open(self) -> Result<ThreadItems, Value> {
        let hydrated = self.threads.ensure_legacy_transcript(self.thread_id());
        hydrated.await.map_err(|error| {
            let mut cause = json!({
                "name": "LegacyV1ThreadImportError",
                "message": error.to_string(),
            });
            if let Some(inner) = &error.cause {
                cause["cause"] = inner.clone();
            }
            let message = format!("Failed to hydrate migrated thread {}", self.thread_id());
            failed(self.thread_id(), message, cause)
        })?;
        if let Some(after_sequence) = self.input.after_sequence
            && let Some((replay, high_water)) = self.replay(after_sequence).await?
        {
            return Ok(self.then_live(replay, high_water));
        }
        let (snapshot, sequence) = self.snapshot().await?;
        Ok(self.then_live(vec![snapshot], sequence))
    }

    async fn snapshot(&self) -> Result<(Value, i64), Value> {
        let input = &self.input;
        // Without a wire form it goes out as it is stored.
        let wire = |projection: Value| {
            project_thread_projection_for_wire_by_value(&projection).unwrap_or(projection)
        };
        if !input.accept_bounded_snapshot {
            let snapshot = self.threads.get_thread_snapshot(self.thread_id()).await;
            let mut snapshot = snapshot.map_err(self.unread())?;
            let sequence = snapshot["snapshotSequence"].as_i64().unwrap_or_default();
            let mut projection = wire(snapshot["projection"].take());
            if input.accept_deduped_bodies {
                projection = dedupe_snapshot_bodies(&projection);
            }
            let item = json!({
                "kind": "snapshot",
                "snapshotSequence": sequence,
                "projection": projection,
            });
            return Ok((item, sequence));
        }
        let limit = |limit: usize| u32::try_from(limit).unwrap_or(u32::MAX);
        let options = SnapshotWindowOptions {
            row_limit: limit(THREAD_HISTORY_SNAPSHOT_ROW_LIMIT),
            user_turn_limit: THREAD_HISTORY_PAGE_POLICY.max_user_turns.map(limit),
            defer_work: input.accept_deferred_work,
            ..SnapshotWindowOptions::default()
        };
        let window = self
            .threads
            .get_thread_snapshot_window(self.thread_id(), &options)
            .await
            .map_err(self.unread())?;
        let sequence = window.snapshot_sequence;
        let item =
            bounded_thread_stream_snapshot_from_wire(BuildBoundedThreadStreamSnapshotInput {
                snapshot_sequence: sequence,
                projection: wire(window.projection),
                compact_turn_items: Some(input.accept_compact_turn_items),
                dedupe_bodies: Some(input.accept_deduped_bodies),
                compact_ids: Some(input.accept_compact_ids),
            });
        Ok((item, sequence))
    }

    /// The events after `after`, and the sequence they go up to. `None` when a snapshot must take
    /// their place.
    async fn replay(&self, after: i64) -> Result<Option<(Vec<Value>, i64)>, Value> {
        let thread_id = self.thread_id();
        let latest = |connection: &Connection| latest_agent_sequence(connection, Some(thread_id));
        let high_water = self.read(unprepared, latest).await?;
        if after > high_water || (after < high_water && after < self.pruned_through().await?) {
            return Ok(None);
        }
        let unmeasured =
            |id: &str| format!("Failed to measure orchestration V2 thread {id} replay");
        let max_events = i64::try_from(THREAD_RESUME_MAX_REPLAY_EVENTS).unwrap_or(i64::MAX);
        let stats = self
            .read(unmeasured, |connection| {
                agent_replay_stats(connection, thread_id, after, high_water, max_events)
            })
            .await?;
        let raw_payload_bytes = usize::try_from(stats.raw_payload_bytes).unwrap_or(usize::MAX);
        if stats.event_count > max_events || !is_thread_replay_raw_payload_safe(raw_payload_bytes) {
            return Ok(None);
        }
        if stats.has_create_event {
            let shell = self.threads.get_thread_shell(thread_id).await;
            let shell = shell.map_err(|error| {
                let message =
                    format!("Failed to locate recreated orchestration V2 thread {thread_id}");
                failed(thread_id, message, orchestrator_defect(&error))
            })?;
            // The kept creation may be of a deleted thread, which has no snapshot.
            if shell.is_some() {
                return Ok(None);
            }
        }
        if after == high_water {
            return Ok(Some((Vec::new(), high_water)));
        }
        let filter = AgentEventFilter {
            through_sequence: Some(high_water),
            thread_id: Some(thread_id.to_owned()),
            ..AgentEventFilter::default()
        };
        let unreplayed = |id: &str| format!("Failed while replaying orchestration V2 thread {id}");
        let page = self
            .read(unreplayed, |connection| {
                read_known_agent_events_page(connection, after, max_events + 1, &filter)
            })
            .await?;
        // Pruning says how far it goes before it deletes, so a pass during the read shows here.
        if after < self.pruned_through().await? {
            return Ok(None);
        }
        let replayed: Vec<Value> = page
            .events
            .into_iter()
            .map(|mut stored| {
                let event = Arc::new(stored["event"].take());
                let event = project_domain_event_for_wire(&event).unwrap_or(event);
                json!({ "kind": "event", "sequence": stored["sequence"], "event": &*event })
            })
            .collect();
        // A deleted thread reads as gone: its replay starts at the deletion.
        let deletion = replayed
            .iter()
            .rposition(|item| item["event"]["type"] == "thread.deleted");
        let replay = coalesce_live_updated_events(&replayed[deletion.unwrap_or(0)..]);
        let plan = decide_thread_resume(DecideThreadResumeInput {
            after_sequence: after,
            high_water,
            replay_event_count: replay.len(),
            replay_encoded_bytes: thread_replay_encoded_bytes(
                &replay,
                THREAD_RESUME_MAX_REPLAY_ENCODED_BYTES,
            ),
        });
        Ok(match plan {
            ThreadResumePlan::Snapshot => None,
            ThreadResumePlan::Replay { .. } => Some((replay, high_water)),
        })
    }

    /// `items`, the marker, then every event after `sequence`.
    fn then_live(self, items: Vec<Value>, sequence: i64) -> ThreadItems {
        let marker = self.input.request_completion_marker;
        let marker = marker.then(|| vec![json!({ "kind": "synchronized" })]);
        let first = (!items.is_empty()).then_some(items);
        // Opened once the client has the rest: until then the events wait in the database.
        let live = stream::once(async move { self.live(sequence) }).flatten();
        stream::iter(first.into_iter().chain(marker).map(Ok))
            .chain(live)
            .boxed()
    }

    fn live(self, sequence: i64) -> ThreadItems {
        let thread_id = self.input.thread_id;
        // The batches carry an error as text only.
        let refused: Arc<Mutex<Option<Value>>> = Arc::default();
        let refusal = Arc::clone(&refused);
        #[allow(clippy::cast_precision_loss)]
        let stored = self.threads.stream_stored_events_from(StreamInput {
            thread_id: Some(thread_id.clone()),
            after_sequence: Some(sequence as f64),
            ..StreamInput::default()
        });
        let events = stored.map(move |stored| match stored {
            Ok(stored) => thread_stream_event_item(&stored)
                .map(Arc::unwrap_or_clone)
                .ok_or_else(|| "A stored event has no sequence.".to_owned()),
            Err(error) => {
                let mut refusal = refusal.lock().unwrap_or_else(PoisonError::into_inner);
                *refusal = Some(orchestrator_defect(&error));
                Err(error.to_string())
            }
        });
        // Dropped with this stream, it ends the task that batches the events.
        let (reading, dropped) = oneshot::channel::<()>();
        let batched = coalesce_thread_live_stream(events.take_until(dropped));
        batched
            .map(move |item| {
                let _reading = &reading;
                item.map(|item| vec![item]).map_err(|error| {
                    let mut refused = refused.lock().unwrap_or_else(PoisonError::into_inner);
                    let cause = refused.take();
                    let cause = cause.unwrap_or_else(
                        || json!({ "name": "LiveStreamBufferError", "message": error }),
                    );
                    let message =
                        format!("Failed while streaming orchestration V2 thread {thread_id}");
                    failed(&thread_id, message, cause)
                })
            })
            .boxed()
    }
}

fn unprepared(thread_id: &str) -> String {
    format!("Failed to prepare orchestration V2 thread {thread_id} replay")
}

impl OrchestrationRuntime {
    /// `orchestration.getThreadProjection`, by value: the latest page of the thread, or the encoded
    /// `OrchestrationV2GetThreadProjectionError`.
    pub async fn thread_projection(&self, thread_id: &str) -> Result<Value, Value> {
        let options = SnapshotWindowOptions {
            row_limit: SNAPSHOT_ROWS,
            ..SnapshotWindowOptions::default()
        };
        let window = self
            .threads
            .get_thread_snapshot_window(thread_id, &options)
            .await
            .map_err(|error| {
                let message = format!("Failed to load orchestration V2 thread {thread_id}");
                failed(thread_id, message, orchestrator_defect(&error))
            })?;
        // Without a wire form it goes out as it is stored.
        let projection = project_thread_projection_for_wire_by_value(&window.projection)
            .unwrap_or(window.projection);
        let sequence = window.snapshot_sequence;
        Ok(build_bounded_thread_projection(&projection, sequence, None).projection)
    }

    /// `orchestration.getTurnItem`: `{ item }`, or the encoded
    /// `OrchestrationV2GetThreadProjectionError`.
    pub async fn turn_item(&self, thread_id: &str, item_id: &str) -> Result<Value, Value> {
        let item = self.threads.get_turn_item(thread_id, item_id).await;
        item.map_err(|error| {
            let message = "Failed to load turn item".to_owned();
            failed(thread_id, message, orchestrator_defect(&error))
        })
    }

    /// The thread is viewed for as long as the stream lives.
    pub fn subscribe_thread(&self, input: ThreadSubscription) -> ThreadItems {
        let viewing = self.stores.thread_viewers.view_owned(&input.thread_id);
        // One for the replay, the snapshot and the live events: it must see all that is sent.
        let mut deduper = input.accept_deduped_bodies.then(LiveBodyDeduper::new);
        let subscriber = Subscriber {
            threads: Arc::clone(&self.threads),
            sql: self.stores.sql.clone(),
            input,
        };
        let mut encode = move |item: Value| {
            let mut item = match &mut deduper {
                None => item,
                Some(deduper) => {
                    let item = Arc::new(item);
                    let deduped = deduper.dedupe(&item);
                    drop(item);
                    Arc::unwrap_or_clone(deduped)
                }
            };
            encode_stream_item(&mut item);
            item
        };
        stream::once(subscriber.open())
            .try_flatten()
            .map_ok(move |items| {
                let _viewing = &viewing;
                items.into_iter().map(&mut encode).collect()
            })
            .boxed()
    }
}
