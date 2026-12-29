//! What a restart of the server does with the messages that it cut.

use pretty_assertions::assert_eq;

use super::*;
use crate::effect_outbox::OrchestrationEffectRequestV2;
use crate::provider_runtime_recovery_service::RecoveryTrigger;

const TRIGGERS: [RecoveryTrigger; 2] = [RecoveryTrigger::Startup, RecoveryTrigger::Shutdown];

async fn reconcile(world: &World, trigger: RecoveryTrigger) {
    let summary = world.runtime.recovery.reconcile(trigger).await.unwrap();
    assert!(summary.skipped_threads.is_empty());
    turns().await;
}

/// `trigger` as a server runs it, and the startup of the next one.
async fn restarted_by(world: World, trigger: RecoveryTrigger) -> World {
    if trigger == RecoveryTrigger::Shutdown {
        reconcile(&world, trigger).await;
    }
    let world = world.restarted().await;
    reconcile(&world, RecoveryTrigger::Startup).await;
    world
}

/// The starts of `command_id` that the worker has yet to run.
async fn pending_starts(world: &World, command_id: &str) -> Vec<OrchestrationEffectRequestV2> {
    let effects = world.effects(command_id).await.into_iter();
    let pending = effects.filter(|effect| effect.status == OrchestrationEffectStatusV2::Pending);
    pending.map(|effect| effect.request).collect()
}

fn start_of(run: &Value) -> OrchestrationEffectRequestV2 {
    OrchestrationEffectRequestV2::ProviderTurnStart {
        run_id: text(run, "id").unwrap().to_owned(),
    }
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:11460
#[tokio::test]
async fn holds_the_queue_of_a_cut_turn_until_it_is_resumed() {
    for trigger in TRIGGERS {
        let world = World::new().await;
        world.provider.hold_turns();
        world.dispatch(create("a", json!({}))).await;
        world.dispatch(message("a", "1", json!({}))).await;
        world.work().await;
        world.dispatch(queue("a", "2", json!({}))).await;
        world.dispatch(queue("a", "3", json!({}))).await;
        let before = world.projection("a").await;
        let queued = [world.run_of("a", "2").await, world.run_of("a", "3").await];

        let world = restarted_by(world, trigger).await;
        world.rebuild().await;
        let resumed = world.runtime.orchestrator.resume_queued_runs().await;
        assert_eq!(resumed.unwrap(), 0);
        world.work().await;
        assert_eq!(world.provider.prompts(), ["Text of 1"], "{trigger:?}");
        assert_eq!(
            world.run_statuses("a").await,
            ["cancelled", "queued", "queued"]
        );
        let held = world.projection("a").await;
        assert_eq!(held["messages"], before["messages"]);
        for run in &queued {
            let id = text(run, "id");
            let expected = spread(run, json!({"queueHeld": true}));
            assert_eq!(find(list(&held, "runs"), id), Some(&expected));
        }

        let edit = json!({"runId": queued[1]["id"], "text": "Edited"});
        world.dispatch(on("a", "queued-run.edit", edit)).await;
        let order = json!({"runId": queued[1]["id"], "beforeRunId": queued[0]["id"]});
        world.dispatch(on("a", "queued-run.reorder", order)).await;
        world.work().await;
        assert_eq!(world.provider.prompts().len(), 1);
        world.dispatch(on("a", "queue.resume", json!({}))).await;
        world.dispatch(on("a", "queue.resume", json!({}))).await;
        world.work().await;
        world.provider.finish();
        world.work().await;
        world.provider.finish();
        world.work().await;
        assert_eq!(
            world.provider.prompts(),
            ["Text of 1", "Edited", "Text of 2"],
            "{trigger:?}"
        );
        assert_eq!(world.run_statuses("a").await.len(), 3);
    }
}

/// Just after a start an instance's own snapshot can be ready with nothing but its default model,
/// while the `ProviderRegistry` list still has the models of the last start.
#[tokio::test]
async fn a_queued_run_starts_after_a_restart_if_the_registry_lists_its_model() {
    let provider = |models: &[&str]| {
        let models = models
            .iter()
            .map(|model| json!({"slug": model, "name": model}));
        let models: Vec<Value> = models.collect();
        json!({"instanceId": "codex", "driver": "codex", "status": "ready", "models": models})
    };
    for listed in [true, false] {
        let world = World::new().await;
        world.provider.hold_turns();
        world.dispatch(create("a", json!({}))).await;
        world.dispatch(message("a", "1", json!({}))).await;
        world.work().await;
        let other = json!({"modelSelection": {"instanceId": "codex", "model": "gpt-5.5"}});
        world.dispatch(queue("a", "2", other)).await;

        let world = restarted_by(world, RecoveryTrigger::Startup).await;
        *world.host.own_snapshot.lock().unwrap() = Some(provider(&["gpt-5.4"]));
        let models: &[&str] = if listed {
            &["gpt-5.4", "gpt-5.5"]
        } else {
            &["gpt-5.4"]
        };
        *world.host.providers.lock().unwrap() = vec![provider(models)];
        world.dispatch(on("a", "queue.resume", json!({}))).await;
        world.work().await;

        let status = world.run_of("a", "2").await["status"].clone();
        let projection = world.projection("a").await;
        let mut items = list(&projection, "turnItems").iter();
        let refused = items.any(|item| item["title"] == "Model is no longer available");
        if listed {
            assert_eq!(world.provider.prompts(), ["Text of 1", "Text of 2"]);
            assert_eq!((status, refused), (json!("running"), false));
        } else {
            assert_eq!(world.provider.prompts(), ["Text of 1"]);
            assert_eq!((status, refused), (json!("failed"), true));
        }
    }
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:11460
#[tokio::test]
async fn puts_a_message_that_no_provider_took_back_in_front_of_the_queue() {
    for trigger in TRIGGERS {
        let world = World::new().await;
        world.provider.hold_turns();
        world.dispatch(create("a", json!({}))).await;
        world.dispatch(message("a", "1", json!({}))).await;
        world.dispatch(queue("a", "2", json!({}))).await;
        world.dispatch(queue("a", "3", json!({}))).await;

        let world = restarted_by(world, trigger).await;
        world.rebuild().await;
        let resumed = world.runtime.orchestrator.resume_queued_runs().await;
        assert_eq!(resumed.unwrap(), 0);
        world.work().await;
        assert!(world.provider.prompts().is_empty(), "{trigger:?}");
        for (id, position) in [("1", 1), ("2", 2), ("3", 3)] {
            let run = world.run_of("a", id).await;
            assert_eq!(run["status"], "queued", "{id}");
            assert_eq!(run["queueHeld"], true, "{id}");
            assert_eq!(run["queuePosition"], position, "{id}");
        }
        let projection = world.projection("a").await;
        let mut items = list(&projection, "turnItems").iter();
        let prompt = items.find(|item| item["messageId"] == "message:1").unwrap();
        assert_eq!(prompt["inputIntent"], "queued_turn");
        assert_eq!(prompt["status"], "pending");
        assert_eq!(prompt["startedAt"], Value::Null);

        world.dispatch(on("a", "queue.resume", json!({}))).await;
        // The server stops again before the worker sent it.
        world.advance(1);
        reconcile(&world, RecoveryTrigger::Startup).await;
        let again = on("a", "queue.resume", json!({"commandId": "resume-again"}));
        world.dispatch(again).await;
        turns().await;
        let first = world.run_of("a", "1").await;
        let start_id = format!(
            "command:system:start-queued:{}",
            text(&first, "id").unwrap()
        );
        assert_eq!(pending_starts(&world, &start_id).await, [start_of(&first)]);

        world.work().await;
        for _ in 0..2 {
            world.provider.finish();
            world.work().await;
        }
        assert_eq!(
            world.provider.prompts(),
            ["Text of 1", "Text of 2", "Text of 3"],
            "{trigger:?}"
        );
        assert_eq!(world.run_statuses("a").await.len(), 3);
    }
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:11651
#[tokio::test]
async fn sends_a_delegated_prompt_again_that_was_cut_before_the_provider_took_it() {
    for trigger in TRIGGERS {
        let world = World::new().await;
        world.host.continues_threads.store(true, Ordering::SeqCst);
        world.dispatch(create("a", json!({}))).await;
        world.dispatch(message("a", "1", json!({}))).await;
        let parent_run = world.run_of("a", "1").await;
        world
            .dispatch(json!({
                "type": "delegated_task.request",
                "commandId": "task",
                "createdBy": "agent",
                "creationSource": "mcp",
                "parentThreadId": "a",
                "parentRunId": parent_run["id"],
                "parentNodeId": parent_run["rootNodeId"],
                "task": "Review the diff",
                "modelSelection": parent_run["modelSelection"],
                "runtimeMode": "full-access",
                "interactionMode": "default",
                "completionWake": "always",
            }))
            .await;
        let parent = world.projection("a").await;
        let child_id = text(&list(&parent, "subagents")[0], "childThreadId").unwrap();
        let before = world.projection(child_id).await;
        let run = &list(&before, "runs")[0];
        // What a turn start commits before the provider accepts the prompt.
        let running = json!({"status": "running", "startedAt": world.iso()});
        let attempt = find(list(&before, "attempts"), text(run, "activeAttemptId")).unwrap();
        let node = find(list(&before, "nodes"), text(run, "rootNodeId")).unwrap();
        let events = [
            ("run.updated", run),
            ("run-attempt.updated", attempt),
            ("node.updated", node),
        ];
        let events = events.map(|(event_type, record)| {
            json!({
                "type": event_type,
                "threadId": child_id,
                "runId": run["id"],
                "nodeId": node["id"],
                "payload": spread(record, running.clone()),
            })
        });
        world.write(events.into(), Vec::new()).await;

        let resend_id = format!("command:restart-resend:{}", text(run, "id").unwrap());
        reconcile(&world, trigger).await;
        assert_eq!(pending_starts(&world, &resend_id).await, [start_of(run)]);
        // The server stops again before the worker sent the prompt.
        let world = world.restarted().await;
        world.host.continues_threads.store(true, Ordering::SeqCst);
        reconcile(&world, RecoveryTrigger::Startup).await;
        let orchestrator = &world.runtime.orchestrator;
        orchestrator.recover_delegated_tasks().await.unwrap();
        turns().await;
        assert_eq!(pending_starts(&world, &resend_id).await, [start_of(run)]);
        let child = world.projection(child_id).await;
        assert_eq!(child["messages"], before["messages"]);
        let runs = list(&child, "runs");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0]["status"], "starting");
        assert_eq!(runs[0]["startedAt"], Value::Null);
        let parent = world.projection("a").await;
        let task = &list(&parent, "subagents")[0];
        assert_eq!(task["status"], "running");
        assert_eq!(task["result"], Value::Null);

        world.provider.hold_turns();
        world.work().await;
        let prompts = world.provider.prompts();
        assert_eq!(prompts.len(), 1, "{trigger:?}: {prompts:?}");
        assert!(prompts[0].contains("Review the diff"), "{prompts:?}");
    }
}

/// With the setting on, the cut turn goes on by itself, once.
#[tokio::test]
async fn a_cut_turn_goes_on_once() {
    let world = World::new().await;
    world.provider.hold_turns();
    world.dispatch(create("a", json!({}))).await;
    world.dispatch(message("a", "1", json!({}))).await;
    world.work().await;

    let world = world.restarted().await;
    world.host.continues_threads.store(true, Ordering::SeqCst);
    reconcile(&world, RecoveryTrigger::Startup).await;
    world.work().await;
    let prompts = world.provider.prompts();
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert!(prompts[1].starts_with("Continue where you left off."));
    assert_eq!(world.run_statuses("a").await, ["cancelled", "running"]);

    world.provider.finish();
    world.work().await;
    let world = world.restarted().await;
    world.host.continues_threads.store(true, Ordering::SeqCst);
    reconcile(&world, RecoveryTrigger::Startup).await;
    world.work().await;
    assert_eq!(world.provider.prompts().len(), 2);
    assert_eq!(world.run_statuses("a").await, ["cancelled", "completed"]);
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:11278
#[tokio::test]
async fn restarts_a_continuation_that_failed_before_its_prompt_unless_stopped() {
    for stopped in [false, true] {
        let world = World::new().await;
        world.host.continues_threads.store(true, Ordering::SeqCst);
        world.dispatch(create("a", json!({}))).await;
        world.dispatch(message("a", "cut", json!({}))).await;
        let cut = world.run_of("a", "cut").await;
        let cut_id = text(&cut, "id").unwrap();
        let now = json!(world.iso());
        let ended = |run: &Value, status: &str| {
            let end = json!({"status": status, "startedAt": now, "completedAt": now});
            json!({
                "type": "run.updated",
                "threadId": "a",
                "runId": run["id"],
                "providerInstanceId": run["providerInstanceId"],
                "payload": spread(run, end),
            })
        };
        let counted = PendingOrchestrationEffectV2 {
            id: format!("effect:restart-continuation:{cut_id}"),
            command_id: "crash-recovery".to_owned(),
            thread_id: "a".to_owned(),
            request: OrchestrationEffectRequestV2::ProviderRuntimeContinue {
                source_run_id: cut_id.to_owned(),
                process_loss_count: Some(2),
                cause: None,
            },
            available_at: None,
        };
        world
            .write(vec![ended(&cut, "cancelled")], vec![counted])
            .await;
        let continuation = json!({
            "createdBy": "agent",
            "creationSource": "server",
            "restartContinuationOfRunId": cut_id,
        });
        world.dispatch(message("a", "goes-on", continuation)).await;
        world.dispatch(queue("a", "queued", json!({}))).await;
        let continuation = world.run_of("a", "goes-on").await;
        let error = json!({
            "id": "error",
            "type": "error",
            "threadId": "a",
            "runId": continuation["id"],
            "nodeId": continuation["rootNodeId"],
            "providerThreadId": continuation["providerThreadId"],
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": 2,
            "status": "failed",
            "title": "Provider failure",
            "startedAt": now,
            "completedAt": now,
            "updatedAt": now,
            "failure": {
                "class": "provider_error",
                "message": "Claude timed out while registering its MCP tools.",
                "code": null,
                "retryable": null,
            },
        });
        let failure = json!({
            "type": "turn-item.updated",
            "threadId": "a",
            "runId": continuation["id"],
            "nodeId": continuation["rootNodeId"],
            "providerInstanceId": continuation["providerInstanceId"],
            "payload": error,
        });
        let events = vec![failure, ended(&continuation, "failed")];
        world.write(events, Vec::new()).await;
        world.work().await;
        assert_eq!(world.run_of("a", "queued").await["queueHeld"], true);
        assert!(world.provider.prompts().is_empty(), "the retry waits");
        let continuation_id = text(&continuation, "id").unwrap();
        let outbox = &world.runtime.stores.event_sink.effect_outbox;
        let retry = outbox.get(format!("effect:restart-continuation:{continuation_id}"));
        assert_eq!(
            retry.await.unwrap().unwrap().request,
            OrchestrationEffectRequestV2::ProviderRuntimeContinue {
                source_run_id: continuation_id.to_owned(),
                process_loss_count: Some(2),
                cause: None,
            }
        );

        if stopped {
            world.dispatch(on("a", "thread.stop", json!({}))).await;
        }
        world.advance(61_000);
        world.work().await;
        let projection = world.projection("a").await;
        let runs = list(&projection, "runs").iter();
        let retries = runs.filter(|run| run["restartContinuationOfRunId"] == continuation_id);
        let expected = usize::from(!stopped);
        assert_eq!(retries.count(), expected, "stopped: {stopped}");
        assert_eq!(world.provider.prompts().len(), expected);
    }
}

/// The notices of thread `a`: run and message.
async fn notices(world: &World) -> Vec<(String, String)> {
    let read = |connection: &rusqlite::Connection| {
        let mut statement = connection.prepare(
            "SELECT run_id, json_extract(payload_json, '$.message')
             FROM orchestration_v2_projection_turn_items
             WHERE thread_id = 'a' AND type = 'system_notice'",
        )?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    };
    world.runtime.stores.sql.run(read).await.unwrap()
}

#[tokio::test]
async fn a_thread_that_cannot_be_recovered_says_so_once_in_its_cut_turn() {
    let world = World::new().await;
    world.provider.hold_turns();
    world.dispatch(create("a", json!({}))).await;
    world.dispatch(message("a", "1", json!({}))).await;
    world.work().await;
    let run = world.run_of("a", "1").await;
    // Deeper than serde_json reads.
    let nested = format!("{}{}", "[".repeat(200), "]".repeat(200));
    let sql = &world.runtime.stores.sql;
    let broken = sql
        .run(|connection| {
            connection.execute(
                "UPDATE orchestration_v2_projection_provider_threads
                 SET payload_json = json_set(payload_json, '$.nested', json(?1))
                 WHERE thread_id = 'a'",
                [&nested],
            )
        })
        .await;
    assert_eq!(broken.unwrap(), 1);

    let mut world = world;
    for _ in 0..2 {
        world = world.restarted().await;
        let (workers, recovered) = world.runtime.start().await.unwrap();
        drop(workers);
        assert_eq!(recovered.skipped_threads, ["a"]);
        let told = notices(&world).await;
        let [(run_id, message)] = told.as_slice() else {
            panic!("{told:?}");
        };
        assert_eq!(Some(run_id.as_str()), text(&run, "id"));
        assert!(message.starts_with("This thread could not be recovered"));
    }
}
