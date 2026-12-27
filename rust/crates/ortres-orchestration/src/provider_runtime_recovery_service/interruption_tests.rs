//! What Node does not promise: a pass that dies half way, a thread that cannot be reconciled, and
//! a second pass over the same threads.

use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

use futures::future::pending;
use ortres_store::control_reads::{
    ProjectionStoreThreadNotFoundError, ProjectionStoreV2Error, single_records,
};
use ortres_store::recovery_thread_ids::get_recovery_thread_ids;
use ortres_store::thread_records::records::get_thread_records;
use tokio::sync::Notify;

use super::test_support::*;
use super::*;
use crate::effect_outbox::sql::SqlEffectOutbox;
use crate::effect_worker::test_support::{FakeSettings, records};
use crate::event_sink::EventSinkWriteError;
use crate::event_sink::sql_context::{EventSinkOptions, SqlEventSink, layer as event_sink_layer};
use crate::event_sink::test_fixture::{NoHosts, database, event, thread};
use crate::event_sink::write_effect::CommitCommandInput;
use crate::provider_commit_batch::BoxError;
use crate::provider_session_manager::test_fixture::codex_capabilities;
use crate::sql_client::SqlClient;

const ALL_FIELDS: [ProjectionRecordField; 15] = [
    ProjectionRecordField::Runs,
    ProjectionRecordField::Attempts,
    ProjectionRecordField::Nodes,
    ProjectionRecordField::Subagents,
    ProjectionRecordField::ProviderSessions,
    ProjectionRecordField::ProviderThreads,
    ProjectionRecordField::ProviderTurns,
    ProjectionRecordField::RuntimeRequests,
    ProjectionRecordField::Messages,
    ProjectionRecordField::Plans,
    ProjectionRecordField::TurnItems,
    ProjectionRecordField::CheckpointScopes,
    ProjectionRecordField::Checkpoints,
    ProjectionRecordField::ContextHandoffs,
    ProjectionRecordField::ContextTransfers,
];

fn not_found(thread_id: &str) -> ProjectionStoreV2Error {
    ProjectionStoreV2Error::ThreadNotFound(ProjectionStoreThreadNotFoundError {
        thread_id: thread_id.to_owned(),
    })
}

/// The real event sink and outbox on one database, which a crash can cut off before and after each
/// write of the recovery.
struct Store {
    sql: SqlClient,
    sink: SqlEventSink,
    now: Arc<AtomicI64>,
    steps: AtomicUsize,
    /// The step at which the server dies.
    dies_at: usize,
    died: Notify,
    broken_thread: Option<&'static str>,
}

impl Store {
    fn new() -> Self {
        let sql = SqlClient::new(database());
        let now = Arc::new(AtomicI64::new(NOW));
        let clock = now.clone();
        let sink = event_sink_layer(
            sql.clone(),
            EventSinkOptions {
                hosts: Arc::new(NoHosts),
                now: Arc::new(move || clock.load(Ordering::SeqCst)),
                batch_provider_commits: true,
                is_viewed: Arc::new(|_| false),
            },
        );
        Self {
            sql,
            sink,
            now,
            steps: AtomicUsize::new(0),
            dies_at: usize::MAX,
            died: Notify::new(),
            broken_thread: None,
        }
    }

    /// The same database under the next server process, a minute later.
    fn restarted(self) -> Self {
        self.now.fetch_add(60_000, Ordering::SeqCst);
        Self {
            steps: AtomicUsize::new(0),
            dies_at: usize::MAX,
            died: Notify::new(),
            broken_thread: None,
            ..self
        }
    }

    async fn step(&self) {
        if self.steps.fetch_add(1, Ordering::SeqCst) == self.dies_at {
            self.died.notify_one();
            pending::<()>().await;
        }
    }

    fn rows(&self, query: &str) -> Vec<String> {
        let connection = self.sql.connection();
        let connection = connection.lock().unwrap();
        let mut statement = connection.prepare(query).unwrap();
        let rows = statement.query_map([], |row| row.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// What a user and the effect worker see: the records' states and the work still to do.
    fn state(&self) -> Vec<Vec<String>> {
        [
            "SELECT run_id || ' ' || status FROM orchestration_v2_projection_runs ORDER BY 1",
            "SELECT turn_item_id || ' ' || status FROM orchestration_v2_projection_turn_items
             ORDER BY 1",
            "SELECT provider_session_id || ' ' || status
             FROM orchestration_v2_projection_provider_sessions ORDER BY 1",
            "SELECT provider_thread_id || ' ' || status
             FROM orchestration_v2_projection_provider_threads ORDER BY 1",
            "SELECT payload_json FROM orchestration_v2_effect_outbox
             WHERE status IN ('pending', 'running') ORDER BY 1",
        ]
        .map(|query| self.rows(query))
        .to_vec()
    }

    async fn seed(&self, events: Vec<Value>) {
        let input = WriteWithEffectsInput {
            events,
            ..WriteWithEffectsInput::default()
        };
        RecoveryEvents::write_with_effects(&self.sink, input)
            .await
            .unwrap();
    }
}

impl RecoveryProjections for Store {
    fn get_recovery_thread_ids(
        &self,
        kind: RecoveryKind,
        include: Option<Vec<String>>,
        exclude: Option<Vec<String>>,
    ) -> BoxFuture<'_, Result<Vec<String>, ProjectionStoreV2Error>> {
        Box::pin(async move {
            let ids = self.sql.read(|connection| {
                get_recovery_thread_ids(connection, kind, include.as_deref(), exclude.as_deref())
            });
            Ok(ids.await.unwrap())
        })
    }

    fn get_runtime_recovery_projection<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<ThreadRecords, ProjectionStoreV2Error>> {
        if self.broken_thread == Some(thread_id) {
            return Box::pin(async move { Err(not_found(thread_id)) });
        }
        self.get_thread_records(thread_id, &ALL_FIELDS, ProjectionRecordFilter::default())
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ProjectionStoreV2Error>> {
        Box::pin(async move {
            let records = self
                .sql
                .read(|connection| get_thread_records(connection, thread_id, fields, &filter));
            Ok(records.await.unwrap())
        })
    }

    fn get_messages_by_id<'a>(
        &'a self,
        thread_id: &'a str,
        message_ids: Vec<String>,
    ) -> BoxFuture<'a, Result<HashMap<String, Value>, ProjectionStoreV2Error>> {
        Box::pin(async move {
            let messages = self.sql.read(|connection| {
                single_records::get_messages_by_id(connection, thread_id, &message_ids)
            });
            Ok(messages.await.unwrap())
        })
    }
}

impl RecoveryEvents for Store {
    fn commit_command(
        &self,
        input: CommitCommandInput,
    ) -> BoxFuture<'_, Result<usize, EventSinkWriteError>> {
        Box::pin(async move {
            self.step().await;
            let cancelled = RecoveryEvents::commit_command(&self.sink, input).await;
            self.step().await;
            cancelled
        })
    }

    fn write_with_effects(
        &self,
        input: WriteWithEffectsInput,
    ) -> BoxFuture<'_, Result<(), EventSinkWriteError>> {
        Box::pin(async move {
            self.step().await;
            let written = RecoveryEvents::write_with_effects(&self.sink, input).await;
            self.step().await;
            written
        })
    }

    fn with_provider_batch<'a>(
        &'a self,
        work: BoxFuture<'a, Result<(), WriteCause>>,
    ) -> BoxFuture<'a, Result<(), WriteCause>> {
        RecoveryEvents::with_provider_batch(&self.sink, work)
    }
}

fn service(store: &Arc<Store>) -> ProviderRuntimeRecoveryService {
    let clock = store.now.clone();
    let now: Clock = Arc::new(move || clock.load(Ordering::SeqCst));
    layer(ProviderRuntimeRecoveryServices {
        settings: Arc::new(FakeSettings::continuing(true)),
        projections: store.clone(),
        event_sink: store.clone(),
        outbox: Arc::new(SqlEffectOutbox::new(store.sql.clone(), now.clone())),
        now,
    })
}

/// One pass of `store`, which `state` describes afterwards.
async fn run_pass(store: Store, trigger: RecoveryTrigger) -> (Store, Vec<String>) {
    let store = Arc::new(store);
    let summary = service(&store).reconcile(trigger).await.unwrap();
    let store = Arc::into_inner(store).unwrap();
    (store, summary.skipped_threads)
}

/// A thread in the middle of a turn, on the session that all threads share. A scheduled prompt has
/// not reached the provider yet.
fn working_thread(name: &str, scheduled: bool) -> Vec<Value> {
    let id = |kind: &str| format!("{kind}:{name}");
    let thread_id = id("thread");
    let native = |id: String| json!({ "driver": "codex", "nativeId": id, "strength": "strong" });
    let (run_status, child_status, started_at) = if scheduled {
        ("starting", "pending", Value::Null)
    } else {
        ("running", "running", json!(NOW_ISO))
    };
    let mut message = json!({
        "createdBy": "user",
        "creationSource": "web",
        "id": id("message"),
        "threadId": thread_id,
        "runId": id("run"),
        "nodeId": id("node"),
        "role": "user",
        "text": "Go on",
        "attachments": [],
        "streaming": false,
        "createdAt": NOW_ISO,
        "updatedAt": NOW_ISO,
    });
    if scheduled {
        message["scheduledTaskId"] = json!("scheduled-task");
    }
    let mut records = vec![
        ("thread.created", thread(&thread_id)),
        (
            "provider-session.attached",
            json!({
                "id": "session:shared",
                "driver": "codex",
                "providerInstanceId": "codex",
                "status": "ready",
                "cwd": "/repository",
                "model": "gpt-5",
                "capabilities": codex_capabilities(),
                "createdAt": NOW_ISO,
                "updatedAt": NOW_ISO,
                "lastError": null,
            }),
        ),
        (
            "provider-thread.updated",
            json!({
                "id": id("provider-thread"),
                "driver": "codex",
                "providerInstanceId": "codex",
                "providerSessionId": "session:shared",
                "appThreadId": thread_id,
                "ownerNodeId": null,
                "nativeThreadRef": native(id("native-thread")),
                "nativeConversationHeadRef": null,
                "status": if scheduled { "idle" } else { "active" },
                "firstRunOrdinal": 1,
                "lastRunOrdinal": 1,
                "handoffIds": [],
                "forkedFrom": null,
                "createdAt": NOW_ISO,
                "updatedAt": NOW_ISO,
            }),
        ),
        (
            "run.created",
            json!({
                "id": id("run"),
                "threadId": thread_id,
                "ordinal": 1,
                "providerInstanceId": "codex",
                "modelSelection": { "instanceId": "codex", "model": "gpt-5" },
                "providerThreadId": id("provider-thread"),
                "userMessageId": id("message"),
                "rootNodeId": id("node"),
                "activeAttemptId": id("attempt"),
                "status": run_status,
                "requestedAt": NOW_ISO,
                "startedAt": started_at,
                "completedAt": null,
                "checkpointId": null,
                "contextHandoffId": null,
            }),
        ),
        (
            "run-attempt.created",
            json!({
                "id": id("attempt"),
                "runId": id("run"),
                "attemptOrdinal": 1,
                "rootNodeId": id("node"),
                "providerInstanceId": "codex",
                "providerThreadId": id("provider-thread"),
                "providerTurnId": if scheduled { Value::Null } else { json!(id("turn")) },
                "reason": "initial",
                "status": child_status,
                "startedAt": started_at,
                "completedAt": null,
            }),
        ),
        (
            "node.updated",
            json!({
                "id": id("node"),
                "threadId": thread_id,
                "runId": id("run"),
                "parentNodeId": null,
                "rootNodeId": id("node"),
                "kind": "root_turn",
                "status": child_status,
                "countsForRun": true,
                "providerThreadId": id("provider-thread"),
                "providerTurnId": null,
                "nativeItemRef": null,
                "runtimeRequestId": null,
                "checkpointScopeId": null,
                "startedAt": started_at,
                "completedAt": null,
            }),
        ),
        ("message.updated", message),
    ];
    if !scheduled {
        records.push((
            "provider-turn.updated",
            json!({
                "id": id("turn"),
                "providerThreadId": id("provider-thread"),
                "nodeId": id("node"),
                "runAttemptId": id("attempt"),
                "nativeTurnRef": native(id("native-turn")),
                "ordinal": 1,
                "status": "running",
                "startedAt": NOW_ISO,
                "completedAt": null,
            }),
        ));
    }
    let numbered = records.into_iter().enumerate();
    numbered
        .map(|(index, (kind, payload))| {
            event(&format!("event:{name}:{index}"), kind, &thread_id, payload)
        })
        .collect()
}

/// Two threads in a turn and one with an unsent scheduled prompt, whose server is gone.
async fn crashed() -> Store {
    let store = Store::new();
    store.seed(working_thread("one", false)).await;
    store.seed(working_thread("two", false)).await;
    store.seed(working_thread("scheduled", true)).await;
    store
}

fn continuing(name: &str) -> String {
    serde_json::to_string(&continue_request(&format!("run:{name}"), 1)).unwrap()
}

#[tokio::test]
async fn a_pass_cut_off_at_any_write_ends_the_same_when_it_runs_again() {
    let (store, skipped) = run_pass(crashed().await, RecoveryTrigger::Startup).await;
    let expected = store.state();
    let steps = store.steps.load(Ordering::SeqCst);
    assert!(skipped.is_empty());
    assert_eq!(
        expected[0],
        [
            "run:one cancelled",
            "run:scheduled starting",
            "run:two cancelled"
        ]
    );
    assert_eq!(expected[2], ["session:shared stopped"]);
    let resend = serde_json::to_string(&OrchestrationEffectRequestV2::ProviderTurnStart {
        run_id: "run:scheduled".to_owned(),
    });
    assert_eq!(
        expected[4],
        [continuing("one"), continuing("two"), resend.unwrap()]
    );
    // Three threads, their session, and the scheduled prompt.
    assert_eq!(steps, 10);

    for dies_at in 0..steps {
        let mut store = crashed().await;
        store.dies_at = dies_at;
        let store = Arc::new(store);
        {
            let service = service(&store);
            tokio::select! {
                biased;
                _ = service.recover() => panic!("survived step {dies_at}"),
                () = store.died.notified() => {}
            }
        }
        let store = Arc::into_inner(store).unwrap().restarted();
        let (store, skipped) = run_pass(store, RecoveryTrigger::Startup).await;
        assert!(skipped.is_empty(), "{dies_at}");
        assert_eq!(store.state(), expected, "cut off at step {dies_at}");
    }
}

#[tokio::test]
async fn recovering_again_changes_nothing() {
    let (store, _) = run_pass(crashed().await, RecoveryTrigger::Startup).await;
    let expected = store.state();
    let (store, skipped) = run_pass(store.restarted(), RecoveryTrigger::Startup).await;
    assert!(skipped.is_empty());
    assert_eq!(store.state(), expected);
}

#[tokio::test]
async fn a_thread_that_cannot_be_read_does_not_undo_the_shutdown_of_the_others() {
    let mut store = crashed().await;
    store.broken_thread = Some("thread:two");
    let (store, skipped) = run_pass(store, RecoveryTrigger::Shutdown).await;
    assert_eq!(skipped, ["thread:two"]);
    let state = store.state();
    assert_eq!(
        state[0],
        [
            "run:one cancelled",
            "run:scheduled starting",
            "run:two running"
        ]
    );
    assert_eq!(state[2], ["session:shared stopped"]);

    let (store, skipped) = run_pass(store.restarted(), RecoveryTrigger::Startup).await;
    assert!(skipped.is_empty());
    assert_eq!(store.state()[0][2], "run:two cancelled");
}

/// A thread with one expired request, which gives it one event to commit.
fn waiting_thread(id: &str) -> Value {
    json!({
        "thread": { "id": id, "projectId": "project", "providerInstanceId": "codex" },
        "runtimeRequests": [{
            "id": format!("request:{id}"),
            "nodeId": format!("node:{id}"),
            "status": "pending",
            "responseCapability": { "type": "live" },
        }],
        "providerSessions": [{
            "id": "session:shared",
            "driver": "codex",
            "providerInstanceId": "codex",
            "status": "ready",
        }],
    })
}

#[tokio::test]
async fn one_broken_thread_does_not_stop_the_recovery_of_the_others() {
    let mut store = FakeStore::reading(&["one", "broken", "two"], |id| match id {
        "broken" => Err(not_found(id)),
        id => Ok(records(&waiting_thread(id))),
    });
    store.reconciled = (3, 4);
    let store = Arc::new(store);
    let summary = recovery(&store, json!({})).recover().await.unwrap();
    assert_eq!(
        summary,
        ProviderRuntimeReconciliationSummary {
            terminalized_runs: 0,
            stopped_sessions: 1,
            closed_requests: 2,
            retired_effects: 4,
            requeued_effects: 3,
            skipped_threads: vec!["broken".to_owned()],
        }
    );
    assert_eq!(
        store.calls(),
        [
            "ids runtime None None",
            "commit one",
            "commit two",
            "write 1 0",
            "drain"
        ]
    );
}

#[tokio::test]
async fn a_shutdown_group_with_a_failed_write_goes_thread_by_thread() {
    let mut store = FakeStore::reading(&["one", "two", "three"], |id| {
        Ok(records(&waiting_thread(id)))
    });
    store.on_commit = Box::new(|input| match input.thread_id.as_str() {
        "two" => Err(EventSinkWriteError {
            event_count: 1,
            command_id: Some(input.command_id.clone()),
            cause: Some(json!("disk full")),
        }),
        _ => Ok(1),
    });
    let store = Arc::new(store);
    let summary = recovery(&store, json!({}))
        .reconcile(RecoveryTrigger::Shutdown)
        .await
        .unwrap();
    assert_eq!(summary.skipped_threads, ["two"]);
    assert_eq!(summary.closed_requests, 2);
    assert_eq!(summary.retired_effects, 2);
    assert_eq!(
        store.calls()[1..],
        [
            "begin",
            "commit one",
            "rollback",
            "commit one",
            "commit three",
            "write 1 0",
            "drain"
        ]
    );
    let committed: Vec<String> = (store.commits().iter())
        .map(|commit| commit.thread_id.clone())
        .collect();
    assert_eq!(committed, ["one", "three"]);
}

#[tokio::test]
async fn a_shutdown_group_that_cannot_commit_fails_the_pass() {
    let mut store = FakeStore::reading(&["one", "two"], |id| Ok(records(&waiting_thread(id))));
    store.batch_fails = true;
    let store = Arc::new(store);
    let error = recovery(&store, json!({}))
        .reconcile(RecoveryTrigger::Shutdown)
        .await
        .unwrap_err();
    assert_eq!(error.operation, RecoveryOperation::Reconcile);
    assert_eq!(error.thread_id, None);
    assert_eq!(
        error.to_string(),
        "Provider runtime recovery failed during reconcile."
    );
    assert!(!store.calls().contains(&"drain".to_owned()));
}

#[tokio::test]
async fn signals_the_cancellations_of_eventless_threads_after_their_group_commits() {
    let mut store = FakeStore::reading(&["one", "two"], |id| {
        Ok(records(&json!({
            "thread": { "id": id, "projectId": "project", "providerInstanceId": "codex" },
        })))
    });
    store.cancelled = vec!["effect".to_owned()];
    let store = Arc::new(store);
    let summary = recovery(&store, json!({}))
        .reconcile(RecoveryTrigger::Shutdown)
        .await
        .unwrap();
    assert_eq!(summary.retired_effects, 2);
    assert_eq!(
        store.calls()[1..],
        [
            "begin",
            "cancel one",
            "cancel two",
            "signal effect effect",
            "drain"
        ]
    );
}

struct UnreadableSettings;

impl RunExecutionServerSettings for UnreadableSettings {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        Box::pin(async {
            let error: BoxError = Arc::new(std::io::Error::other("settings.json is locked"));
            Err(error)
        })
    }
}

#[tokio::test]
async fn unreadable_settings_recover_the_run_and_continue_nothing() {
    let projection = crate::restart_continuation::tests::make_projection();
    let store = Arc::new(FakeStore::of(&projection));
    let service = layer(ProviderRuntimeRecoveryServices {
        settings: Arc::new(UnreadableSettings),
        projections: store.clone(),
        event_sink: store.clone(),
        outbox: store.clone(),
        now: Arc::new(|| NOW),
    });
    service.prepare_for_shutdown().await.unwrap();
    assert!(store.calls().is_empty());
    assert_eq!(service.recover().await.unwrap().terminalized_runs, 1);
    assert!(store.commit().effects.is_empty());
}
