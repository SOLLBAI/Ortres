//! The cases of `CheckpointCaptureService.test.ts` with a stand-in for the checkpoint service.
//! Those over the real one are in `ortresd`'s `checkpoint_service::tests`.

use std::sync::Mutex;

use futures::FutureExt;
use ortres_store::projection_apply::ProjectionWriter;
use pretty_assertions::assert_eq;

use super::*;
use crate::event_sink::test_fixture::{NoHosts, database, event, thread};
use crate::thread_command_executor;

const THREAD: &str = "thread:capture";
const RUN: &str = "run:capture";
const SCOPE: &str = "scope:capture";
const NODE: &str = "node:capture";
const PROVIDER_THREAD: &str = "provider-thread:capture";
const NOW: &str = "2026-10-06T14:00:00.000Z";
const LATER: &str = "2026-10-06T14:00:01.000Z";

fn apply(connection: &rusqlite::Connection, event: &Value) {
    let writer = ProjectionWriter {
        connection,
        hosts: &NoHosts,
    };
    writer.apply(event, None).unwrap();
}

fn run(status: &str, completed_at: Option<&str>) -> Value {
    json!({
        "id": RUN,
        "threadId": THREAD,
        "ordinal": 1,
        "providerInstanceId": "codex",
        "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
        "providerThreadId": PROVIDER_THREAD,
        "userMessageId": "message:capture",
        "rootNodeId": NODE,
        "activeAttemptId": null,
        "status": status,
        "requestedAt": NOW,
        "startedAt": NOW,
        "completedAt": completed_at,
        "checkpointId": null,
        "contextHandoffId": null,
    })
}

fn node(status: &str, completed_at: Option<&str>) -> Value {
    json!({
        "id": NODE,
        "threadId": THREAD,
        "runId": RUN,
        "parentNodeId": null,
        "rootNodeId": NODE,
        "kind": "root_turn",
        "status": status,
        "countsForRun": true,
        "providerThreadId": PROVIDER_THREAD,
        "providerTurnId": null,
        "nativeItemRef": null,
        "runtimeRequestId": null,
        "checkpointScopeId": SCOPE,
        "startedAt": NOW,
        "completedAt": completed_at,
    })
}

fn checkpoint(ordinal: i64, run_id: Option<&str>, status: &str) -> Value {
    json!({
        "id": format!("checkpoint:{ordinal}"),
        "threadId": THREAD,
        "scopeId": SCOPE,
        "runId": run_id,
        "nodeId": NODE,
        "parentCheckpointId": null,
        "ordinalWithinScope": ordinal,
        "appRunOrdinal": run_id.map(|_| ordinal),
        "ref": format!("checkpoint-ref:{ordinal}"),
        "status": status,
        "files": [],
        "capturedAt": NOW,
    })
}

/// A checkpoint service whose capture of run 1 works. Nothing else may be asked: the baseline is
/// already there.
struct Captured {
    sql: SqlClient,
    /// Events to apply while Git captures.
    meanwhile: Mutex<Vec<Value>>,
    /// Untracked paths the capture reports as left out.
    skipped_paths: Mutex<Vec<String>>,
}

impl CaptureCheckpoints for Captured {
    fn repository_scopes(
        &self,
        _: Value,
        _: String,
        _: Option<String>,
    ) -> BoxFuture<'_, Vec<Value>> {
        std::future::ready(Vec::new()).boxed()
    }

    fn nested_scope_paths(&self, _: Vec<Value>) -> BoxFuture<'_, HashMap<String, Vec<String>>> {
        panic!("the thread has no repositories")
    }

    fn captures_so_far(&self, _: &str) -> u64 {
        0
    }

    fn materialize_baseline_checkpoint(&self, _: MaterializeBaselineInput) -> BoxFuture<'_, Value> {
        panic!("a baseline that is ready is not materialized")
    }

    fn capture(&self, _: CaptureInput) -> BoxFuture<'_, Value> {
        async move {
            let events = std::mem::take(&mut *self.meanwhile.lock().unwrap());
            let applied = self
                .sql
                .run(|connection| events.iter().for_each(|event| apply(connection, event)));
            applied.await;
            checkpoint(1, Some(RUN), "ready")
        }
        .boxed()
    }

    fn capture_repository(
        &self,
        _: CaptureRepositoryInput,
    ) -> BoxFuture<'_, Option<CapturedRepository>> {
        panic!("the thread has no repositories")
    }

    fn capture_with_skipped(&self, input: CaptureInput) -> BoxFuture<'_, (Value, Vec<String>)> {
        let skipped_paths = self.skipped_paths.lock().unwrap().clone();
        async move { (self.capture(input).await, skipped_paths) }.boxed()
    }
}

struct Applied {
    sql: SqlClient,
    committed: Mutex<Vec<Value>>,
}

impl CaptureEvents for Applied {
    fn commit_command(
        &self,
        input: CommitCommandInput,
    ) -> BoxFuture<'_, Result<(), EventSinkWriteError>> {
        async move {
            let events = &input.events;
            let applied = self
                .sql
                .run(|connection| events.iter().for_each(|event| apply(connection, event)));
            applied.await;
            self.committed.lock().unwrap().extend(input.events);
            Ok(())
        }
        .boxed()
    }
}

struct World {
    sql: SqlClient,
    events: Arc<Applied>,
    checkpoints: Arc<Captured>,
    service: CheckpointCaptureServiceV2,
}

impl World {
    /// A thread with `run`, `node`, and a ready baseline.
    async fn new(run: Value, node: Value) -> Self {
        let sql = SqlClient::new(database());
        let events = Arc::new(Applied {
            sql: sql.clone(),
            committed: Mutex::default(),
        });
        let checkpoints = Arc::new(Captured {
            sql: sql.clone(),
            meanwhile: Mutex::default(),
            skipped_paths: Mutex::default(),
        });
        let service = layer(CaptureServices {
            sql: sql.clone(),
            events: Arc::clone(&events) as Arc<dyn CaptureEvents>,
            checkpoints: Arc::clone(&checkpoints) as Arc<dyn CaptureCheckpoints>,
            thread_commands: Arc::new(thread_command_executor::make()),
            now: Arc::new(|| 1_791_295_260_000),
        });
        let world = Self {
            sql,
            events,
            checkpoints,
            service,
        };
        let provider_thread = json!({
            "id": PROVIDER_THREAD,
            "driver": "codex",
            "providerInstanceId": "codex",
            "providerSessionId": null,
            "appThreadId": THREAD,
            "ownerNodeId": NODE,
            "nativeThreadRef": null,
            "nativeConversationHeadRef": null,
            "status": "idle",
            "firstRunOrdinal": 1,
            "lastRunOrdinal": 1,
            "handoffIds": [],
            "forkedFrom": null,
            "createdAt": NOW,
            "updatedAt": NOW,
        });
        let scope = json!({
            "id": SCOPE,
            "threadId": THREAD,
            "runId": RUN,
            "nodeId": NODE,
            "parentScopeId": null,
            "providerThreadId": PROVIDER_THREAD,
            "kind": "root_run",
            "ordinalWithinParent": 0,
            "advancesAppRunCount": true,
            "cwd": "/repo",
            "createdAt": NOW,
        });
        world.apply("thread.created", thread(THREAD)).await;
        world.apply("run.updated", run).await;
        world.apply("node.updated", node).await;
        world
            .apply("provider-thread.updated", provider_thread)
            .await;
        world.apply("checkpoint-scope.created", scope).await;
        let baseline = checkpoint(0, None, "ready");
        world.apply("checkpoint.captured", baseline).await;
        world
    }

    async fn apply(&self, event_type: &str, payload: Value) {
        let event = event("seed", event_type, THREAD, payload);
        self.sql.run(|connection| apply(connection, &event)).await;
    }

    async fn execute(&self, scope_id: &str) -> Result<(), CheckpointCaptureExecutionError> {
        let input = CaptureExecuteInput {
            thread_id: THREAD.to_owned(),
            run_id: RUN.to_owned(),
            scope_id: scope_id.to_owned(),
        };
        self.service.execute(&input).await
    }

    fn committed(&self) -> Vec<Value> {
        std::mem::take(&mut *self.events.committed.lock().unwrap())
    }

    async fn context(&self) -> CheckpointCaptureContext {
        let read = self
            .sql
            .read(|connection| get_checkpoint_capture_context(connection, THREAD, RUN, SCOPE));
        let mut context = read.await.unwrap();
        context.preserved_checkpoint_ordinals.sort_unstable();
        context
    }
}

fn run_updated(events: &[Value]) -> &Value {
    let found = events.iter().find(|event| event["type"] == "run.updated");
    found.expect("the run is updated")
}

#[tokio::test]
async fn reports_checkpoint_size_skips_in_a_system_notice() {
    let world = World::new(run("completed", Some(NOW)), node("completed", Some(NOW))).await;
    *world.checkpoints.skipped_paths.lock().unwrap() =
        vec!["build/output.bin".to_owned(), "data/train.bin".to_owned()];
    world.execute(SCOPE).await.unwrap();
    let events = world.committed();
    let notice = events
        .iter()
        .find(|event| {
            event["type"] == "turn-item.updated" && event["payload"]["type"] == "system_notice"
        })
        .expect("the skipped paths are reported");
    assert_eq!(notice["payload"]["status"], "completed");
    let message = notice["payload"]["message"].as_str().unwrap();
    assert!(message.contains("build/output.bin"));
    assert!(message.contains("data/train.bin"));
}

#[tokio::test]
async fn captures_without_decoding_history_or_losing_a_newer_delegated_completion() {
    let mut stale = run("completed", Some(NOW));
    stale["delegatedCompletion"] =
        json!({ "disposition": "open", "nextGeneration": 1, "delivery": null });
    let world = World::new(stale.clone(), node("completed", Some(NOW))).await;
    let obsolete = format!(
        r#"INSERT OR REPLACE INTO orchestration_v2_projection_turn_items
          (turn_item_id, thread_id, run_id, node_id, provider_thread_id, provider_turn_id,
            parent_item_id, ordinal, type, status, updated_at, payload_json)
          VALUES ('obsolete-history', '{THREAD}', '{RUN}', '{NODE}', NULL, NULL,
            NULL, 1, 'assistant_message', 'completed', '{NOW}', '{{"obsolete":true}}');
        UPDATE orchestration_v2_projection_checkpoints
          SET payload_json = json_set(payload_json, '$.files', 'obsolete file summary')
          WHERE checkpoint_id = 'checkpoint:0';"#
    );
    let broken = world.sql.run(|connection| {
        connection.execute_batch(&obsolete).unwrap();
        let fields = [ProjectionRecordField::TurnItems];
        get_thread_records(connection, THREAD, &fields, &Default::default()).is_err()
    });
    assert!(broken.await, "the history cannot be decoded");

    let incomplete = world.execute("missing-scope").await.unwrap_err();
    assert_eq!(incomplete.cause.to_string(), INCOMPLETE_TARGET);
    world.execute(SCOPE).await.unwrap();
    let events = world.committed();
    // The run completed when its provider turn ended; capture only attaches the checkpoint.
    let updated = run_updated(&events);
    assert_eq!(updated["payload"]["status"], "completed");
    assert_eq!(updated["payload"]["completedAt"], NOW);
    assert_eq!(updated["payload"]["checkpointId"], "checkpoint:1");
    assert!(events.iter().all(|event| event["type"] != "node.updated"));
    // Left out, so the projection keeps a newer cohort.
    assert_eq!(updated["payload"].get("delegatedCompletion"), None);

    let newer = json!({
        "disposition": "open",
        "nextGeneration": 2,
        "delivery": { "generation": 1, "messageId": "message:delivery", "taskIds": ["node:task"] },
    });
    stale["delegatedCompletion"] = newer.clone();
    world.apply("run.updated", stale).await;
    world.apply("run.updated", updated["payload"].clone()).await;
    let projected = world.context().await.run.unwrap();
    assert_eq!(projected["status"], "completed");
    assert_eq!(projected["checkpointId"], "checkpoint:1");
    assert_eq!(projected["delegatedCompletion"], newer);
    world.execute(SCOPE).await.unwrap();
    assert_eq!(world.committed(), [Value::Null; 0]);
}

#[tokio::test]
async fn does_not_capture_a_stopped_run_that_a_rollback_already_discarded() {
    let discarded = run("rolled_back", Some(NOW));
    let world = World::new(discarded, node("interrupted", Some(NOW))).await;
    world.execute(SCOPE).await.unwrap();
    assert_eq!(world.committed(), [Value::Null; 0]);
    let projected = world.context().await.run.unwrap();
    assert_eq!(projected["status"], "rolled_back");
    assert_eq!(projected["checkpointId"], Value::Null);
}

#[tokio::test]
async fn ends_a_waiting_run_as_interrupted_when_stop_was_accepted_before_capture() {
    let world = World::new(run("waiting", None), node("waiting", None)).await;
    let request = json!({
        "id": "item:interrupt-request",
        "threadId": THREAD,
        "runId": RUN,
        "nodeId": NODE,
        "providerThreadId": PROVIDER_THREAD,
        "providerTurnId": null,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": 1,
        "status": "completed",
        "title": "Interrupt requested",
        "startedAt": NOW,
        "completedAt": NOW,
        "updatedAt": NOW,
        "type": "run_interrupt_request",
        "message": "Stopped by user",
    });
    world.apply("turn-item.updated", request).await;
    world.execute(SCOPE).await.unwrap();
    let events = world.committed();
    assert_eq!(run_updated(&events)["payload"]["status"], "interrupted");
    let answered = (events.iter()).any(|event| event["payload"]["type"] == "run_interrupt_result");
    assert!(answered, "the accepted Stop must be paired with a result");
}

#[tokio::test]
async fn records_the_checkpoint_and_keeps_a_run_cancelled() {
    for during_capture in [false, true] {
        let cancelled = [
            ("run.updated", run("cancelled", Some(LATER))),
            ("node.updated", node("cancelled", Some(LATER))),
        ];
        let world = if during_capture {
            let world = World::new(run("waiting", None), node("waiting", None)).await;
            let events = cancelled.map(|(kind, payload)| event("cancel", kind, THREAD, payload));
            *world.checkpoints.meanwhile.lock().unwrap() = events.into();
            world
        } else {
            let [(_, run), (_, node)] = cancelled;
            World::new(run, node).await
        };
        world.execute(SCOPE).await.unwrap();
        let events = world.committed();
        run_updated(&events);
        world.execute(SCOPE).await.unwrap();
        assert_eq!(world.committed(), [Value::Null; 0]);
        let context = world.context().await;
        let projected = context.run.unwrap();
        assert_eq!(projected["status"], "cancelled");
        assert_eq!(projected["checkpointId"], "checkpoint:1");
        assert_eq!(projected["completedAt"], LATER);
        assert_eq!(context.root_node.unwrap()["status"], "cancelled");
        assert_eq!(context.preserved_checkpoint_ordinals, [0, 1]);

        // A rewind leaves the run's checkpoint stale; the next capture must rebaseline it.
        let stale = checkpoint(1, Some(RUN), "stale");
        world.apply("checkpoint.captured", stale).await;
        assert_eq!(world.context().await.preserved_checkpoint_ordinals, [0]);
        // A failed capture still records which run ended there; the next must keep that link.
        let failed = checkpoint(1, Some(RUN), "error");
        world.apply("checkpoint.captured", failed).await;
        assert_eq!(world.context().await.preserved_checkpoint_ordinals, [0, 1]);
    }
}

/// Stop and deletion commit under the thread's lock, which a capture may hold only to finalize.
#[tokio::test]
async fn holds_the_threads_lock_only_while_it_commits() {
    let world = World::new(run("completed", Some(NOW)), node("completed", Some(NOW))).await;
    let commands = Arc::clone(&world.service.services.thread_commands);
    let (free, stopped) = tokio::sync::oneshot::channel::<()>();
    let stop = commands.with_lock(THREAD.to_owned(), async {
        stopped.await.unwrap();
        let mut stopped = run("completed", Some(NOW));
        stopped["activeAttemptId"] = "attempt:2".into();
        world.apply("run.updated", stopped).await;
    });
    let capture = async {
        let mut executed = std::pin::pin!(world.execute(SCOPE));
        // Captured, and waiting for the lock.
        assert!((&mut executed).now_or_never().is_none());
        free.send(()).unwrap();
        executed.await.unwrap();
    };
    tokio::join!(stop, capture);
    assert_eq!(world.committed(), [Value::Null; 0]);
}

#[test]
fn an_execution_error_names_its_cause() {
    let error = CheckpointCaptureExecutionError::new(
        THREAD,
        RUN,
        SCOPE,
        RunExecutionCause("disk full".into()),
    );
    let cause = std::error::Error::source(&error).expect("a cause");
    assert_eq!(cause.to_string(), "disk full");
}
