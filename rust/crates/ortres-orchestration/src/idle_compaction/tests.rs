use std::sync::{Arc, Mutex};

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use ortres_shared::server_settings::ServerSettings;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::settings::resolve_idle_compaction;
use super::window::idle_compaction_window;
use super::{IdleCompactionService, IdleCompactionServices};
use crate::background_projections::BackgroundProjections;
use crate::orchestrator::helpers::{list, spread};
use crate::provider_commit_batch::BoxError;
use crate::provider_session_manager::test_fixture::clock::{TestClock, settle};
use crate::pull_request_sync_reactor::BackgroundOrchestrator;
use crate::run_execution_service::RunExecutionServerSettings;

/// `NOW` of `record.mts`.
const NOW_MS: i64 = 1_777_636_800_000;
const MINUTE_MS: i64 = 60_000;

fn recorded() -> impl Iterator<Item = Value> {
    include_str!("../../../../fixtures/golden/idle_compaction/node.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
}

fn records_of(projection: &Value) -> ThreadRecords {
    let rows = |key: &str| list(projection, key).to_vec();
    ThreadRecords {
        thread: projection["thread"].clone(),
        runs: rows("runs"),
        messages: rows("messages"),
        provider_threads: rows("providerThreads"),
        provider_turns: rows("providerTurns"),
        runtime_requests: rows("runtimeRequests"),
        turn_items: rows("turnItems"),
        context_transfers: rows("contextTransfers"),
        ..ThreadRecords::default()
    }
}

#[test]
fn a_thread_compacts_when_node_compacted_it() {
    let cases: Vec<Value> = recorded()
        .filter(|case| case.get("records").is_some())
        .collect();
    assert_eq!(cases.len(), 45);
    for case in cases {
        let window = idle_compaction_window(&records_of(&case["records"]), NOW_MS);
        let window = window.map_or(Value::Null, |window| {
            json!({
                "runId": window.run_id,
                "startMs": window.start_ms,
                "endMs": window.end_ms,
            })
        });
        assert_eq!(window, case["window"], "{}", case["name"]);
    }
}

#[test]
fn an_instance_has_the_mode_that_node_resolved() {
    let cases: Vec<Value> = recorded()
        .filter(|case| case.get("settings").is_some())
        .collect();
    assert_eq!(cases.len(), 35);
    for case in cases {
        let settings = case["settings"].as_object().unwrap();
        let mode = resolve_idle_compaction(settings, "claude");
        assert_eq!(mode, case["mode"], "{}", case["settings"]);
    }
}

/// `records({ cacheExpiresInMs })`.
fn records(cache_expires_in_ms: i64) -> ThreadRecords {
    let case = recorded().next().unwrap();
    let mut records = records_of(&case["records"]);
    let expires_at = ortres_store::payload_scalars::format_iso_millis(NOW_MS + cache_expires_in_ms);
    records.provider_turns[0]["tokenUsage"]["promptCacheExpiresAt"] = json!(expires_at);
    records
}

/// Every service, and what it was asked.
struct World {
    clock: Arc<TestClock>,
    settings: Value,
    records: ThreadRecords,
    events: Vec<Value>,
    history_reads: Mutex<usize>,
    dispatched: Mutex<Vec<Value>>,
}

impl BackgroundOrchestrator for World {
    fn dispatch(&self, command: Value) -> BoxFuture<'_, Result<(), BoxError>> {
        self.dispatched.lock().unwrap().push(command);
        Box::pin(async { Ok(()) })
    }

    fn stream_domain_events(&self) -> BoxStream<'static, Result<Value, BoxError>> {
        stream::iter(self.events.clone()).map(Ok).boxed()
    }
}

impl BackgroundProjections for World {
    fn get_thread<'a>(&'a self, _thread_id: &'a str) -> BoxFuture<'a, Result<Value, BoxError>> {
        Box::pin(async { Ok(self.records.thread.clone()) })
    }

    fn get_thread_records<'a>(
        &'a self,
        _thread_id: &'a str,
        _fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, BoxError>> {
        *self.history_reads.lock().unwrap() += 1;
        let mut records = self.records.clone();
        let run_ids = filter.message_run_ids.unwrap();
        let is_asked = |message: &Value| run_ids.iter().any(|id| message["runId"] == *id);
        records.messages.retain(is_asked);
        Box::pin(async move { Ok(records) })
    }

    fn get_runtime_request<'a>(
        &'a self,
        _thread_id: &'a str,
        _request_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, BoxError>> {
        panic!("the service reads no single request");
    }
}

impl RunExecutionServerSettings for World {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        Box::pin(async { Ok(self.settings.as_object().unwrap().clone()) })
    }
}

fn completed(run: &Value) -> Value {
    json!({
        "id": format!("completed-{}", run["id"]),
        "type": "run.updated",
        "threadId": "idle-thread",
        "runId": run["id"],
        "payload": run,
    })
}

/// Starts the service at `NOW_MS` and passes `after_ms`.
async fn run_service(
    records: ThreadRecords,
    settings: Value,
    events: Vec<Value>,
    after_ms: i64,
) -> Arc<World> {
    let clock = Arc::new(TestClock::default());
    clock.adjust(NOW_MS).await;
    let world = Arc::new(World {
        clock,
        settings,
        records,
        events,
        history_reads: Mutex::default(),
        dispatched: Mutex::default(),
    });
    let service = IdleCompactionService::new(IdleCompactionServices {
        orchestrator: world.clone(),
        projections: world.clone(),
        settings: world.clone(),
        clock: world.clock.clone(),
        provider_sessions: None,
        activation: None,
    });
    service.start();
    settle().await;
    world.clock.adjust(after_ms).await;
    world
}

struct Scenario {
    mode: &'static str,
    instance: &'static str,
    /// `None` when the settings do not name the instance.
    configured: Option<Value>,
    project_disabled: bool,
    reads: usize,
}

#[tokio::test]
async fn loads_history_only_for_eligible_idle_compaction() {
    let claude = || Some(json!({ "driver": "claudeAgent", "enabled": true }));
    let overridden = |mode: &str| {
        let instance = claude().unwrap();
        Some(spread(
            &instance,
            json!({ "config": { "idleCompaction": mode } }),
        ))
    };
    let codex = || Some(json!({ "driver": "codex", "enabled": true }));
    let scenario = |mode, configured, reads| Scenario {
        mode,
        instance: "claudeAgent",
        configured,
        project_disabled: false,
        reads,
    };
    let before = "beforeCacheExpires";
    let on = |instance, scenario| Scenario {
        instance,
        ..scenario
    };
    for scenario in [
        scenario("onReturn", claude(), 0),
        scenario("off", claude(), 0),
        scenario(before, claude(), 1),
        scenario(before, overridden("off"), 0),
        scenario("onReturn", overridden(before), 1),
        Scenario {
            project_disabled: true,
            ..scenario(before, claude(), 0)
        },
        scenario(
            before,
            Some(json!({ "driver": "claudeAgent", "enabled": false })),
            0,
        ),
        on("codex", scenario(before, codex(), 0)),
        on("custom-codex", scenario(before, codex(), 0)),
        on("custom-claude", scenario(before, claude(), 1)),
        // Node's test still expects a read here, and fails: an instance that the settings do not
        // name is off.
        scenario(before, None, 0),
    ] {
        let instance = json!(scenario.instance);
        let mut records = records(2 * MINUTE_MS);
        records.thread["providerInstanceId"] = instance.clone();
        records.runs[0]["providerInstanceId"] = instance.clone();
        records.provider_threads[0]["providerInstanceId"] = instance;
        let mut settings = json!({
            "idleCompaction": scenario.mode,
            "providerInstances": {},
            "projectSettingsOverrides": {},
        });
        if let Some(configured) = &scenario.configured {
            settings["providerInstances"][scenario.instance] = configured.clone();
            records.provider_threads[0]["driver"] = configured["driver"].clone();
        }
        if scenario.project_disabled {
            settings["projectSettingsOverrides"]["project"] =
                json!({ "providerInstances": { "claudeAgent": { "enabled": false } } });
        }
        let events = vec![completed(&records.runs[0])];
        let world = run_service(records, settings.clone(), events, 0).await;
        assert_eq!(
            *world.history_reads.lock().unwrap(),
            scenario.reads,
            "{settings}"
        );
        assert_eq!(
            world.dispatched.lock().unwrap().len(),
            scenario.reads,
            "{settings}"
        );
    }
}

#[test]
fn a_background_command_allows_compaction_while_scheduled_work_does_not() {
    let base = records(10 * MINUTE_MS);
    assert!(
        !idle_compaction_window(&base, NOW_MS)
            .unwrap()
            .has_native_background_work
    );

    let mut command = base.clone();
    command.turn_items.push(json!({
        "id": "item-1",
        "type": "command_execution",
        "status": "running",
        "runId": "run-1",
        "input": "sleep 9",
    }));
    let window =
        idle_compaction_window(&command, NOW_MS).expect("compacts while a background command runs");
    assert!(window.has_native_background_work);

    let mut scheduled = base.clone();
    scheduled.provider_threads[0]["pendingBackgroundTasks"] = json!([{
        "taskId": "claude-scheduled-wakeup",
        "description": "Scheduled wakeup",
        "kind": "background_task",
    }]);
    assert_eq!(idle_compaction_window(&scheduled, NOW_MS), None);

    let mut cron = base.clone();
    cron.provider_threads[0]["pendingBackgroundTasks"] = json!([{
        "taskId": "claude-session-cron:daily",
        "description": "Scheduled job",
        "kind": "command",
    }]);
    assert_eq!(idle_compaction_window(&cron, NOW_MS), None);

    let mut task = base;
    task.provider_threads[0]["pendingBackgroundTasks"] = json!([{
        "taskId": "task-1",
        "description": "Build",
        "kind": "command",
    }]);
    let window = idle_compaction_window(&task, NOW_MS)
        .expect("compacts while a background command task runs");
    assert!(window.has_native_background_work);
}

#[tokio::test]
async fn compacts_an_idle_thread_with_a_background_command() {
    let settings = json!({
        "idleCompaction": "beforeCacheExpires",
        "providerInstances": { "claudeAgent": { "driver": "claudeAgent", "enabled": true } },
    });
    let mut records = records(10 * MINUTE_MS);
    records.turn_items.push(json!({
        "id": "item-1",
        "type": "command_execution",
        "status": "running",
        "runId": "run-1",
        "input": "sleep 9",
    }));
    let ended = completed(&records.runs[0]);
    let world = run_service(records, settings, vec![ended], 9 * MINUTE_MS).await;
    let dispatched = world.dispatched.lock().unwrap().clone();
    assert_eq!(dispatched.len(), 1);
    assert_eq!(dispatched[0]["text"], "/compact");
}

#[tokio::test]
async fn keeps_the_latest_runs_compaction_when_an_earlier_run_reports_completed_again() {
    let mut records = records(10 * MINUTE_MS);
    let earlier = records.runs[0].clone();
    let later = spread(
        &earlier,
        json!({ "id": "run-2", "ordinal": 2, "userMessageId": "message-2" }),
    );
    let cancelled = spread(
        &earlier,
        json!({
            "id": "run-3",
            "ordinal": 3,
            "userMessageId": "message-3",
            "status": "cancelled",
            "startedAt": null,
        }),
    );
    records.runs = vec![earlier.clone(), later.clone(), cancelled];
    let message = spread(
        &records.messages[0],
        json!({ "id": "message-2", "runId": "run-2", "text": "Keep going" }),
    );
    records.messages.push(message);
    // A delegated completion on the earlier run lands after the later run completed.
    let events = vec![completed(&later), completed(&earlier)];
    let settings = json!({
        "idleCompaction": "beforeCacheExpires",
        "providerInstances": { "claudeAgent": { "driver": "claudeAgent", "enabled": true } },
    });
    let world = run_service(records, settings, events, 9 * MINUTE_MS).await;
    let dispatched = world.dispatched.lock().unwrap().clone();
    assert_eq!(
        dispatched,
        [json!({
            "type": "message.dispatch",
            "commandId": "server:idle-compact:idle-thread:run-2",
            "messageId": "idle-compact:idle-thread:run-2",
            "threadId": "idle-thread",
            "text": "/compact",
            "attachments": [],
            "createdBy": "agent",
            "creationSource": "server",
            "idleCompaction": "beforeCacheExpires",
            "dispatchMode": { "type": "start_immediately" },
        })]
    );
}

#[tokio::test]
async fn a_run_compacts_once_and_a_restart_does_not_wait_for_it_again() {
    let settings = json!({
        "idleCompaction": "beforeCacheExpires",
        "providerInstances": { "claudeAgent": { "driver": "claudeAgent", "enabled": true } },
    });
    let records = records(10 * MINUTE_MS);
    let ended = completed(&records.runs[0]);
    let command_ids = async |events: Vec<Value>, after_ms: i64| {
        let world = run_service(records.clone(), settings.clone(), events, after_ms).await;
        let dispatched = world.dispatched.lock().unwrap().clone();
        let ids = dispatched
            .iter()
            .map(|command| command["commandId"].clone());
        ids.collect::<Vec<Value>>()
    };
    let compacted = command_ids(vec![ended.clone(), ended.clone()], 9 * MINUTE_MS).await;
    assert_eq!(compacted.len(), 1);
    // A repeated end after a restart asks under the same id, whose receipt answers it.
    let again = command_ids(vec![ended.clone()], 9 * MINUTE_MS).await;
    assert_eq!(again, compacted);

    // Node keeps the wait in memory too: a stop before its end leaves the thread as it is.
    assert!(command_ids(vec![ended], 0).await.is_empty());
    assert!(command_ids(Vec::new(), 9 * MINUTE_MS).await.is_empty());
}
