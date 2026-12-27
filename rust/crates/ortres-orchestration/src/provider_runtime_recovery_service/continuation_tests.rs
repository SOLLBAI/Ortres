use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use ortres_store::control_reads::{ProjectionStoreThreadNotFoundError, ProjectionStoreV2Error};
use serde_json::{Value, json};
use tokio::sync::{Barrier, watch};

use super::test_support::*;
use super::*;
use crate::effect_outbox::OrchestrationEffectStatusV2;
use crate::effect_worker::test_support::{FakeSettings, FakeThreads, records};
use crate::event_sink::EventSinkWriteError;
use crate::event_sink::write_effect::CommitCommandInput;
use crate::restart_continuation::tests::make_projection;
use crate::restart_continuation::{
    ContinueRestartedRunInput, RestartContinuationServices, continue_restarted_run,
};

fn continuing() -> Value {
    json!({ "continueThreadsAfterServerUpdate": true })
}

fn committed_requests(store: &FakeStore) -> Vec<OrchestrationEffectRequestV2> {
    store
        .commits()
        .iter()
        .flat_map(|commit| requests(&commit.effects))
        .collect()
}

fn written_requests(store: &FakeStore) -> Vec<OrchestrationEffectRequestV2> {
    store
        .writes()
        .iter()
        .flat_map(|write| requests(&write.effects))
        .collect()
}

/// `backgroundSubagent.turnItem`.
fn background_subagent_item() -> Value {
    json!({
        "id": "turn-item:background-subagent",
        "runId": "run:restart",
        "nodeId": null,
        "providerThreadId": "provider-thread:restart",
        "providerInstanceId": "codex",
        "type": "subagent",
        "subagentId": "subagent:background",
        "title": "Background reviewer",
        "status": "running",
    })
}

#[tokio::test]
async fn recovers_an_admitted_continuation_after_another_crash_before_provider_start() {
    let mut starting = make_projection();
    starting["runs"][0]["status"] = json!("starting");
    starting["runs"][0]["restartContinuationOfRunId"] = json!("run:previous-crash");
    starting["providerThreads"][0]["status"] = json!("idle");
    starting["providerSessions"][0]["status"] = json!("stopped");
    starting["providerTurns"] = json!([]);
    let starting = records(&starting);
    let continued = restart_continuation_run(&starting, NOW).map(|run| run["id"].clone());
    assert_eq!(continued, Some(json!("run:restart")));

    // Marked running, but the provider never accepted its prompt.
    let mut running = make_projection();
    running["runs"][0]["restartContinuationOfRunId"] = json!("run:previous-crash");
    running["providerTurns"] = json!([]);
    let store = Arc::new(FakeStore::of(&running));
    recovery(&store, continuing())
        .reconcile(RecoveryTrigger::Startup)
        .await
        .unwrap();
    assert_eq!(
        committed_requests(&store),
        vec![continue_request("run:restart", 1)]
    );
}

#[tokio::test]
async fn atomically_records_restart_intent_with_cancellation_when_opt_in_is_s_and_project_override_is_s()
 {
    for (enabled, project_override) in [
        (false, None),
        (true, None),
        (false, Some(true)),
        (true, Some(false)),
    ] {
        let row = format!("{enabled} {project_override:?}");
        let overrides = match project_override {
            None => json!({}),
            Some(value) => json!({
                "restart-project": { "continueThreadsAfterServerUpdate": value },
            }),
        };
        let mut store = FakeStore::of(&make_projection());
        store.on_commit = Box::new(|_| Ok(1));
        let store = Arc::new(store);
        let settings = json!({
            "continueThreadsAfterServerUpdate": enabled,
            "projectSettingsOverrides": overrides,
        });
        recovery(&store, settings)
            .reconcile(RecoveryTrigger::Startup)
            .await
            .unwrap();
        let commit = store.commit();
        assert!(
            payloads(&commit.events, "run.updated")
                .iter()
                .any(|run| run["status"] == "cancelled"),
            "{row}"
        );
        let expected = if project_override.unwrap_or(enabled) {
            vec![continue_request("run:restart", 1)]
        } else {
            Vec::new()
        };
        assert_eq!(requests(&commit.effects), expected, "{row}");
    }
}

#[tokio::test]
async fn lets_a_cut_blocking_delegate_task_wake_its_parent_like_an_async_task() {
    let task = |id: &str, completion_wake: &str, status: &str| {
        json!({
            "id": id,
            "threadId": "thread:restart",
            "runId": "run:restart",
            "origin": "app_owned",
            "childThreadId": format!("thread:{id}"),
            "driver": "codex",
            "providerInstanceId": "codex",
            "completionWake": completion_wake,
            "status": status,
            "result": null,
        })
    };
    let mut projection = make_projection();
    projection["subagents"] = json!([
        task("task:waited", "settled_only", "running"),
        task("task:async", "always", "running"),
        task("task:finished", "settled_only", "completed"),
    ]);
    let store = Arc::new(FakeStore::of(&projection));
    recovery(&store, continuing())
        .reconcile(RecoveryTrigger::Startup)
        .await
        .unwrap();
    let commit = store.commit();
    let upgraded: Vec<(Value, Value)> = payloads(&commit.events, "subagent.updated")
        .iter()
        .map(|row| (row["id"].clone(), row["completionWake"].clone()))
        .collect();
    assert_eq!(upgraded, vec![(json!("task:waited"), json!("always"))]);
}

#[tokio::test]
async fn wakes_a_s_run_to_restart_the_native_subagent_it_waited_on() {
    for status in ["running", "waiting"] {
        let item = |id: &str, extra: Value| {
            let base = json!({
                "id": id,
                "threadId": "thread:restart",
                "runId": "run:restart",
                "nodeId": null,
                "status": "running",
            });
            spread(&base, extra)
        };
        let mut projection = make_projection();
        projection["runs"][0]["status"] = json!(status);
        projection["providerTurns"][0]["status"] = json!(if status == "waiting" {
            "completed"
        } else {
            "running"
        });
        projection["turnItems"] = json!([
            item(
                "item:native",
                json!({
                    "type": "subagent",
                    "origin": "provider_native",
                    "providerThreadId": "provider-thread:child",
                    "nativeItemRef": { "driver": "codex", "nativeId": "agent-1" },
                    "title": "Sleeper",
                    "childThreadId": "thread:child",
                }),
            ),
            item(
                "item:shell",
                json!({
                    "type": "command_execution",
                    "providerThreadId": "provider-thread:restart",
                    "input": "ls",
                }),
            ),
        ]);
        let store = Arc::new(FakeStore::of(&projection));
        recovery(&store, continuing())
            .reconcile(RecoveryTrigger::Startup)
            .await
            .unwrap();
        let commit = store.commit();
        let mut work = vec![json!({
            "kind": "subagent",
            "label": "Sleeper (id agent-1)",
            "id": "item:native",
        })];
        if status == "waiting" {
            work.push(json!({ "kind": "shell", "label": "ls", "id": "item:shell" }));
        }
        let expected = json!({ "runId": "run:restart", "restartCancelledBackgroundWork": work });
        assert_eq!(
            payloads(&commit.events, "run.background-work-cancelled"),
            vec![&expected],
            "{status}"
        );
        assert_eq!(
            requests(&commit.effects),
            vec![continue_request("run:restart", 1)],
            "{status}"
        );
    }
}

#[tokio::test]
async fn prepares_no_continuation_for_background_work_another_provider_thread_launched() {
    let mut projection = make_projection();
    projection["runs"][0]["status"] = json!("completed");
    projection["providerTurns"][0]["status"] = json!("completed");
    projection["turnItems"] = json!([{
        "id": "turn-item:claude-subagent",
        "runId": "run:claude",
        "providerThreadId": "provider-thread:claude",
        "type": "subagent",
        "status": "running",
    }]);
    let store = Arc::new(FakeStore::of(&projection));
    recovery(&store, continuing())
        .prepare_for_shutdown()
        .await
        .unwrap();
    assert_eq!(store.writes().len(), 0);

    projection["turnItems"][0]["providerThreadId"] = json!("provider-thread:restart");
    let own_store = Arc::new(FakeStore::of(&projection));
    recovery(&own_store, continuing())
        .prepare_for_shutdown()
        .await
        .unwrap();
    assert_eq!(own_store.writes().len(), 1);
    assert_eq!(
        written_requests(&own_store),
        vec![continue_request("run:restart", 0)]
    );
}

#[tokio::test]
async fn cleans_up_background_work_of_a_0_run_in_project_1_and_wakes_it_only_for_awaited_work_4() {
    let dev_server_item = json!({
        "id": "turn-item:dev-server",
        "runId": "run:restart",
        "nodeId": null,
        "providerThreadId": "provider-thread:restart",
        "providerInstanceId": "codex",
        "type": "command_execution",
        "input": "vp run dev",
        "status": "running",
    });
    let subagent_work = json!({
        "kind": "subagent",
        "label": "Background reviewer",
        "id": "turn-item:background-subagent",
    });
    let shell_work = json!({
        "kind": "shell",
        "label": "vp run dev",
        "id": "turn-item:dev-server",
    });
    // (status, project, is the subagent, follow-up)
    for (status, project_id, subagent, follow_up) in [
        ("completed", "project:scratch", true, false),
        ("waiting", "restart-project", true, false),
        ("completed", "restart-project", false, false),
        ("waiting", "project:scratch", false, false),
        ("completed", "restart-project", true, true),
    ] {
        let wakes = subagent;
        let mut projection = make_projection();
        projection["thread"]["projectId"] = json!(project_id);
        projection["runs"][0]["status"] = json!(status);
        if follow_up {
            let unaccepted = spread(
                &projection["runs"][0],
                json!({
                    "id": "run:follow-up",
                    "ordinal": 2,
                    "activeAttemptId": "attempt:follow-up",
                    "userMessageId": "message:follow-up",
                    "status": "running",
                    "startedAt": NOW_ISO,
                }),
            );
            projection["runs"].as_array_mut().unwrap().push(unaccepted);
        }
        projection["providerTurns"][0]["status"] = json!("completed");
        projection["turnItems"] = json!([if subagent {
            background_subagent_item()
        } else {
            dev_server_item.clone()
        }]);
        projection["subagents"] = if subagent {
            json!([{
                "id": "subagent:background",
                "runId": "run:restart",
                "origin": "provider_native",
                "driver": "codex",
                "providerInstanceId": "codex",
                "status": "running",
                "result": null,
            }])
        } else {
            json!([])
        };
        let work = if subagent {
            &subagent_work
        } else {
            &shell_work
        };
        for trigger in [RecoveryTrigger::Startup, RecoveryTrigger::Shutdown] {
            let row = format!(
                "{status} {project_id} subagent={subagent} follow_up={follow_up} {}",
                trigger.as_str()
            );
            let mut store = FakeStore::of(&projection);
            store.messages = vec![json!({ "id": "message:follow-up", "createdBy": "user" })];
            let store = Arc::new(store);
            let service = recovery(&store, continuing());
            if trigger == RecoveryTrigger::Shutdown {
                service.prepare_for_shutdown().await.unwrap();
            }
            service.reconcile(trigger).await.unwrap();
            let commit = store.commit();
            let mut recorded = written_requests(&store);
            recorded.extend(requests(&commit.effects));
            let loss_count = if trigger == RecoveryTrigger::Shutdown {
                0
            } else {
                1
            };
            let expected = if wakes {
                vec![continue_request("run:restart", loss_count)]
            } else {
                Vec::new()
            };
            assert_eq!(recorded, expected, "{row}");
            assert!(
                payloads(&commit.events, "turn-item.updated")
                    .iter()
                    .any(|item| item["status"] == "cancelled"),
                "{row}"
            );
            let note = commit
                .events
                .iter()
                .find(|event| event["type"] == "run.background-work-cancelled")
                .unwrap_or_else(|| panic!("no note: {row}"));
            assert_eq!(note["runId"], "run:restart", "{row}");
            assert_eq!(
                note["payload"]["restartCancelledBackgroundWork"],
                json!([work]),
                "{row}"
            );
            if status == "completed" {
                assert!(
                    !commit.events.iter().any(|event| {
                        event["type"] == "run.updated" && event["runId"] == "run:restart"
                    }),
                    "{row}"
                );
            }
        }
    }
}

#[tokio::test]
async fn does_not_cancel_or_resume_a_run_that_completes_while_shutdown_intent_commits() {
    let projection = Arc::new(Mutex::new(make_projection()));
    let read = projection.clone();
    let written = projection.clone();
    let mut store = FakeStore::reading(&["thread:restart"], move |_| {
        Ok(records(&read.lock().unwrap()))
    });
    store.on_write = Box::new(move |input: &WriteWithEffectsInput| {
        assert_eq!(input.events.len(), 0);
        assert!(matches!(
            input.effects[0].request,
            OrchestrationEffectRequestV2::ProviderRuntimeContinue { .. }
        ));
        written.lock().unwrap()["runs"][0]["status"] = json!("completed");
        Ok(())
    });
    let store = Arc::new(store);
    let service = recovery(&store, continuing());
    service.prepare_for_shutdown().await.unwrap();
    assert_eq!(store.writes().len(), 1);
    service.reconcile(RecoveryTrigger::Shutdown).await.unwrap();
    assert!(
        !store
            .commits()
            .iter()
            .any(|commit| !payloads(&commit.events, "run.updated").is_empty())
    );

    let read = projection.clone();
    let threads = FakeThreads::reading(move |_, _, _| Ok(records(&read.lock().unwrap())));
    let settings = FakeSettings::continuing(true);
    let now: Clock = Arc::new(|| NOW);
    continue_restarted_run(
        RestartContinuationServices {
            threads: &threads,
            settings: &settings,
            now: &now,
        },
        ContinueRestartedRunInput {
            thread_id: "thread:restart",
            source_run_id: "run:restart",
            process_loss_count: None,
            cause: None,
        },
    )
    .await
    .unwrap();
    assert!(threads.commands().is_empty());
}

#[tokio::test]
async fn persists_recovery_after_count_s_and_s_work() {
    for (previous_count, status) in [(3, "running"), (3, "completed"), (3, "waiting")] {
        let mut projection = make_projection();
        projection["runs"][0]["status"] = json!(status);
        projection["runs"][0]["restartContinuationOfRunId"] = json!("run:previous-loss");
        projection["runs"][0]["requestedAt"] = json!("2026-10-03T11:38:00.000Z");
        projection["providerTurns"][0]["status"] = json!(if status == "running" {
            "running"
        } else {
            "completed"
        });
        projection["turnItems"] = if status == "running" {
            json!([])
        } else {
            json!([background_subagent_item()])
        };
        let mut store = FakeStore::of(&projection);
        store.effects = vec![stored_effect(
            "effect:restart-continuation:run:previous-loss",
            "command:previous-loss",
            continue_request("run:previous-loss", previous_count),
            OrchestrationEffectStatusV2::Succeeded,
            1,
        )];
        let store = Arc::new(store);
        recovery(&store, continuing())
            .reconcile(RecoveryTrigger::Startup)
            .await
            .unwrap();
        let expected = if status == "running" {
            previous_count + 1
        } else {
            1
        };
        assert_eq!(
            requests(&store.commit().effects),
            vec![continue_request("run:restart", expected)],
            "{status}"
        );
    }
}

#[tokio::test]
async fn prepares_later_threads_continuations_when_one_thread_fails() {
    let store = Arc::new(FakeStore::reading(
        &["thread:broken", "thread:restart"],
        |id| {
            if id == "thread:broken" {
                Err(ProjectionStoreV2Error::ThreadNotFound(
                    ProjectionStoreThreadNotFoundError {
                        thread_id: id.to_owned(),
                    },
                ))
            } else {
                Ok(records(&make_projection()))
            }
        },
    ));
    recovery(&store, continuing())
        .prepare_for_shutdown()
        .await
        .unwrap();
    assert_eq!(
        written_requests(&store),
        vec![continue_request("run:restart", 0)]
    );
    assert_eq!(store.writes().len(), 1);
}

/// Holds both reads until both started, and both writes until the test releases them.
struct Gates {
    reading: Barrier,
    /// The two writers and the test.
    writing: Barrier,
    writes: AtomicUsize,
    committed: watch::Sender<bool>,
}

impl RecoveryProjections for Gates {
    fn get_recovery_thread_ids(
        &self,
        _: RecoveryKind,
        _: Option<Vec<String>>,
        _: Option<Vec<String>>,
    ) -> BoxFuture<'_, Result<Vec<String>, ProjectionStoreV2Error>> {
        Box::pin(async {
            Ok(vec![
                "thread:restart".to_owned(),
                "thread:second".to_owned(),
            ])
        })
    }

    fn get_runtime_recovery_projection<'a>(
        &'a self,
        _: &'a str,
    ) -> BoxFuture<'a, Result<ThreadRecords, ProjectionStoreV2Error>> {
        Box::pin(async {
            self.reading.wait().await;
            Ok(records(&make_projection()))
        })
    }

    fn get_thread_records<'a>(
        &'a self,
        _: &'a str,
        _: &'a [ProjectionRecordField],
        _: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ProjectionStoreV2Error>> {
        panic!("unused getThreadRecords")
    }

    fn get_messages_by_id<'a>(
        &'a self,
        _: &'a str,
        _: Vec<String>,
    ) -> BoxFuture<'a, Result<HashMap<String, Value>, ProjectionStoreV2Error>> {
        panic!("unused getMessagesById")
    }
}

impl RecoveryEvents for Gates {
    fn commit_command(
        &self,
        _: CommitCommandInput,
    ) -> BoxFuture<'_, Result<usize, EventSinkWriteError>> {
        panic!("unused commitCommand")
    }

    fn write_with_effects(
        &self,
        _: WriteWithEffectsInput,
    ) -> BoxFuture<'_, Result<(), EventSinkWriteError>> {
        Box::pin(async {
            let mut committed = self.committed.subscribe();
            self.writes.fetch_add(1, Ordering::SeqCst);
            self.writing.wait().await;
            committed.wait_for(|done| *done).await.unwrap();
            Ok(())
        })
    }

    fn with_provider_batch<'a>(
        &'a self,
        _: BoxFuture<'a, Result<(), WriteCause>>,
    ) -> BoxFuture<'a, Result<(), WriteCause>> {
        panic!("unused withProviderBatch")
    }
}

#[tokio::test]
async fn prepares_independent_continuations_together_and_waits_for_durable_writes() {
    let gates = Arc::new(Gates {
        reading: Barrier::new(2),
        writing: Barrier::new(3),
        writes: AtomicUsize::new(0),
        committed: watch::Sender::new(false),
    });
    let service = layer(ProviderRuntimeRecoveryServices {
        settings: Arc::new(FakeSettings::continuing(true)),
        projections: gates.clone(),
        event_sink: gates.clone(),
        outbox: Arc::new(FakeStore::of(&make_projection())),
        now: Arc::new(|| NOW),
    });
    let mut prepare = std::pin::pin!(service.prepare_for_shutdown());
    tokio::select! {
        biased;
        _ = &mut prepare => panic!("returned before both writes started"),
        _ = gates.writing.wait() => {}
    }
    assert_eq!(gates.writes.load(Ordering::SeqCst), 2);
    assert!(futures::poll!(prepare.as_mut()).is_pending());
    gates.committed.send_replace(true);
    prepare.await.unwrap();
}

#[tokio::test]
async fn skips_restart_discovery_when_no_project_enables_continuation() {
    let store = Arc::new(FakeStore::of(&make_projection()));
    let service = recovery(&store, json!({ "continueThreadsAfterServerUpdate": false }));
    service.prepare_for_shutdown().await.unwrap();
    service.prepare_for_shutdown().await.unwrap();
    assert_eq!(store.calls(), Vec::<String>::new());
}
