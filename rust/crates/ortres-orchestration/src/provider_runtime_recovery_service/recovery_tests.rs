use std::sync::Arc;

use serde_json::{Value, json};

use super::test_support::*;
use super::*;
use crate::effect_outbox::OrchestrationEffectStatusV2;
use crate::effect_worker::test_support::records;

/// A run with the fields that every stored run has; `changes` replaces them.
fn run(id: &str, status: &str, changes: Value) -> Value {
    let base = json!({
        "id": id,
        "status": status,
        "ordinal": 1,
        "providerInstanceId": "codex",
        "userMessageId": format!("message:{id}"),
        "requestedAt": "2026-10-03T11:00:00.000Z",
        "startedAt": "2026-10-03T11:00:00.000Z",
    });
    spread(&base, changes)
}

async fn reconcile(store: &Arc<FakeStore>) -> ProviderRuntimeReconciliationSummary {
    recovery(store, json!({}))
        .reconcile(RecoveryTrigger::Startup)
        .await
        .unwrap()
}

fn first<'a>(events: &'a [Value], kind: &str) -> Option<&'a Value> {
    payloads(events, kind).first().copied()
}

fn cancelled_events<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|event| event["type"] == kind && event["payload"]["status"] == "cancelled")
        .collect()
}

fn sorted_payload_ids<'a>(events: &[&'a Value]) -> Vec<&'a str> {
    let mut ids: Vec<&str> = events
        .iter()
        .map(|event| event["payload"]["id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    ids
}

fn by_payload_id<'a>(events: &[&'a Value], id: &str) -> &'a Value {
    events
        .iter()
        .copied()
        .find(|event| event["payload"]["id"] == id)
        .unwrap()
}

/// `(runId, kinds)` of each `run.background-work-cancelled`.
fn cancelled_kinds(events: &[Value]) -> Vec<(Value, Vec<Value>)> {
    payloads(events, "run.background-work-cancelled")
        .into_iter()
        .map(|payload| {
            let work = payload["restartCancelledBackgroundWork"]
                .as_array()
                .unwrap();
            let kinds = work.iter().map(|work| work["kind"].clone()).collect();
            (payload["runId"].clone(), kinds)
        })
        .collect()
}

#[tokio::test]
async fn expires_orphaned_runtime_requests_before_command_readiness() {
    let store = Arc::new(FakeStore::of(&json!({
        "thread": { "id": "thread_recovery_requests", "providerInstanceId": "codex" },
        "runtimeRequests": [{
            "id": "request_orphaned",
            "nodeId": "node_orphaned",
            "status": "pending",
            "responseCapability": { "type": "not_resumable", "reason": "old process" },
        }],
    })));
    recovery(&store, json!({})).recover().await.unwrap();
    let command = store.commit();
    assert_eq!(command.events[0]["type"], "runtime-request.updated");
    assert_eq!(command.events[0]["payload"]["status"], "expired");
    assert_eq!(
        command.events[0]["payload"]["responseCapability"]["type"],
        "not_resumable"
    );
}

#[tokio::test]
async fn preserves_async_questions_across_startup_and_shutdown() {
    let store = Arc::new(FakeStore::of(&json!({
        "thread": { "id": "async-recovery-thread", "providerInstanceId": "codex" },
        "runtimeRequests": [{
            "id": "async-recovery-request",
            "nodeId": "async-recovery-node",
            "status": "pending",
            "responseCapability": { "type": "message" },
        }],
    })));
    assert_eq!(reconcile(&store).await.closed_requests, 0);
    assert_eq!(reconcile(&store).await.closed_requests, 0);
    assert!(store.commits().is_empty());
}

#[tokio::test]
async fn preserves_a_replayable_waiting_run_while_cancelling_its_process_bound_background_work() {
    let run_id = "run_waiting_checkpoint";
    let provider_thread_id = "provider_thread_waiting_checkpoint";
    let item_id = "turn_item_waiting_checkpoint";
    let mut store = FakeStore::of(&json!({
        "thread": { "id": "thread_waiting_checkpoint", "providerInstanceId": "codex" },
        "providerThreads": [{
            "id": provider_thread_id,
            "driver": "claude",
            "providerInstanceId": "claude",
            "status": "idle",
            "pendingBackgroundTasks": [{
                "taskId": item_id,
                "description": "Finish background task",
                "kind": "background_task",
            }],
        }],
        "runs": [run(run_id, "waiting", json!({
            "providerInstanceId": "claude",
            "providerThreadId": provider_thread_id,
        }))],
        "turnItems": [{
            "id": item_id,
            "runId": run_id,
            "nodeId": null,
            "providerThreadId": provider_thread_id,
            "type": "command_execution",
            "status": "running",
        }],
    }));
    store.effects = vec![stored_effect(
        "effect:capture",
        &format!("command:effect:checkpoint.capture:{run_id}"),
        OrchestrationEffectRequestV2::CheckpointCapture {
            run_id: run_id.to_owned(),
            scope_id: "scope".to_owned(),
        },
        OrchestrationEffectStatusV2::Running,
        1,
    )];
    store.reconciled = (1, 0);
    let store = Arc::new(store);

    let summary = reconcile(&store).await;
    assert_eq!(summary.terminalized_runs, 0);
    assert_eq!(summary.requeued_effects, 1);

    let events = store.commit().events;
    assert!(payloads(&events, "run.updated").is_empty());
    assert_eq!(
        cancelled_kinds(&events),
        [(json!(run_id), vec![json!("shell")])]
    );
    assert!(
        payloads(&events, "turn-item.updated")
            .iter()
            .any(|item| item["id"] == item_id && item["status"] == "cancelled")
    );
    assert!(
        payloads(&events, "provider-thread.updated")
            .iter()
            .any(|thread| thread["id"] == provider_thread_id
                && thread["pendingBackgroundTasks"] == json!([]))
    );
}

#[tokio::test]
async fn records_cancelled_work_on_the_provider_thread_that_lost_it_after_a_provider_switch() {
    let claude_run = "run_switch_note_claude";
    let codex_run = "run_switch_note_codex";
    let claude_thread = "provider_thread_switch_note_claude";
    let codex_thread = "provider_thread_switch_note_codex";
    let store = Arc::new(FakeStore::of(&json!({
        "thread": { "id": "thread_switch_note", "providerInstanceId": "codex" },
        "providerThreads": [
            {
                "id": claude_thread,
                "ownerNodeId": null,
                "driver": "claudeAgent",
                "providerInstanceId": "claude",
                "status": "idle",
                "pendingBackgroundTasks": [{
                    "taskId": "task-claude",
                    "description": "Watch the build",
                    "kind": "background_task",
                }],
            },
            {
                "id": codex_thread,
                "ownerNodeId": null,
                "driver": "codex",
                "providerInstanceId": "codex",
                "status": "idle",
            },
        ],
        "runs": [
            run(claude_run, "completed", json!({
                "providerInstanceId": "claude",
                "providerThreadId": claude_thread,
            })),
            run(codex_run, "completed", json!({
                "ordinal": 2,
                "providerThreadId": codex_thread,
            })),
        ],
        "turnItems": [{
            "id": "turn_item_switch_note_subagent",
            "runId": claude_run,
            "nodeId": null,
            "providerThreadId": claude_thread,
            "nativeItemRef": null,
            "type": "subagent",
            "title": "Background subagent",
            "status": "running",
        }],
    })));

    reconcile(&store).await;
    assert_eq!(
        cancelled_kinds(&store.commit().events),
        [(json!(claude_run), vec![json!("subagent"), json!("task")])]
    );
}

#[tokio::test]
async fn cancels_a_stale_waiting_run_when_no_checkpoint_capture_can_finish_it() {
    let store = Arc::new(FakeStore::of(&json!({
        "thread": { "id": "thread_stale_waiting", "providerInstanceId": "codex" },
        "runs": [run("run_stale_waiting", "waiting", json!({}))],
    })));
    assert_eq!(reconcile(&store).await.terminalized_runs, 1);
    let events = store.commit().events;
    assert_eq!(
        first(&events, "run.updated").unwrap()["status"],
        "cancelled"
    );
}

#[tokio::test]
async fn recovery_closes_a_secret_card_but_leaves_link_and_feedback_cards_and_an_unread_steer_open()
{
    let run_id = "run_secret_recovery";
    let attempt_id = "attempt_secret_recovery";
    let store = Arc::new(FakeStore::of(&json!({
        "thread": { "id": "thread_secret_recovery", "providerInstanceId": "codex" },
        "providerTurns": [{ "runAttemptId": attempt_id, "status": "running" }],
        "runs": [run(run_id, "running", json!({ "activeAttemptId": attempt_id }))],
        "turnItems": [
            {
                "id": "turn-item:secret-request:recovery",
                "threadId": "thread_secret_recovery",
                "runId": run_id,
                "nodeId": null,
                "type": "secret_request",
                "status": "waiting",
                "secretStatus": "pending",
                "label": "GitHub token",
                "reason": "Used as GH_TOKEN.",
            },
            {
                "id": "turn-item:link-request:recovery",
                "threadId": "thread_secret_recovery",
                "runId": run_id,
                "nodeId": null,
                "type": "link_request",
                "status": "waiting",
                "linkStatus": "pending",
                "url": "https://box.example.ts.net",
                "reason": "Run the suite there.",
            },
            {
                "id": "turn-item:steer:recovery",
                "threadId": "thread_secret_recovery",
                "runId": run_id,
                "nodeId": null,
                "type": "user_message",
                "status": "pending",
                "inputIntent": "steer",
                "messageId": "message:steer:recovery",
            },
        ],
    })));

    reconcile(&store).await;
    let events = store.commit().events;
    let cards = payloads(&events, "turn-item.updated");
    let secret = cards
        .iter()
        .find(|card| card["type"] == "secret_request")
        .unwrap();
    assert_eq!(secret["status"], "cancelled");
    assert_eq!(secret["secretStatus"], "cancelled");
    // Nothing in memory waits on a link card; the user can still answer it.
    // Claude never reported reading the steer, so the orchestrator queues it.
    assert!(
        !cards
            .iter()
            .any(|card| card["type"] == "link_request" || card["type"] == "user_message")
    );
}

const STEERED_STARTED_AT: &str = "2026-11-01T19:34:40.403Z";

/// The store of one row of `recovers $0 work after restart`.
fn restart_store(scenario: &str) -> FakeStore {
    let status = if scenario.starts_with("starting") {
        "starting"
    } else if scenario.starts_with("running") {
        "running"
    } else {
        scenario
    };
    let running = status == "running";
    let resume = scenario == "running-resume";
    let started_at = if running || scenario == "starting-steered" {
        json!(STEERED_STARTED_AT)
    } else {
        Value::Null
    };
    let attempt_started_at = if running {
        started_at.clone()
    } else {
        Value::Null
    };
    let child_status = if running { "running" } else { "pending" };
    let thread_id = "thread_queued_restart";
    let run_id = "run_queued_restart";
    let attempt_id = "attempt_queued_restart";
    let steered_attempt_id = "attempt_queued_restart_steered";
    let root_node_id = "node_queued_restart";

    let mut thread = json!({
        "id": thread_id,
        "providerInstanceId": "codex",
        "archivedAt": null,
        "deletedAt": null,
        "settledOverride": null,
        "snoozedUntil": (scenario == "running-delegated-snoozed")
            .then_some("2099-07-25T09:00:00.000Z"),
        "lineage": {
            "parentThreadId": null,
            "relationshipToParent": null,
            "rootThreadId": thread_id,
        },
        "forkedFrom": null,
    });
    if resume {
        thread["limitRecovery"] = json!({
            "runId": "run_queued_restart_limited",
            "resetAt": "2026-11-01T19:34:00.000Z",
            "autoResume": true,
        });
    }

    let mut stored_run = run(
        run_id,
        status,
        json!({
            "startedAt": started_at,
            "rootNodeId": root_node_id,
            "activeAttemptId": attempt_id,
            "userMessageId": "message_queued_restart",
            "queuePosition": 1,
        }),
    );
    if resume {
        stored_run["usageLimitContinuationOfRunId"] = json!("run_queued_restart_limited");
    }
    if status == "preparing" {
        stored_run["workspacePreparation"] = json!({
            "type": "worktree",
            "baseRef": "parent-local-commit",
            "startFromOrigin": false,
        });
    }

    let mut runtime_requests = Vec::new();
    if scenario.ends_with("request") {
        let node_id = if scenario == "starting-own-request" {
            root_node_id
        } else {
            "other-run-request"
        };
        runtime_requests.push(json!({
            "id": "pending-recovery-request",
            "nodeId": node_id,
            "kind": "user_input",
            "status": "pending",
            "responseCapability": { "type": "message" },
        }));
    }

    let mut provider_turns = Vec::new();
    let mut attempts = Vec::new();
    if scenario == "starting-steered" {
        provider_turns.push(json!({
            "id": "provider_turn_queued_restart_steered",
            "runAttemptId": steered_attempt_id,
            "status": "interrupted",
        }));
        attempts.push(json!({
            "id": steered_attempt_id,
            "runId": run_id,
            "rootNodeId": root_node_id,
            "status": "interrupted",
        }));
    }
    attempts.push(json!({
        "id": attempt_id,
        "runId": run_id,
        "rootNodeId": root_node_id,
        "status": child_status,
        "startedAt": attempt_started_at,
    }));

    let mut nodes = Vec::new();
    if scenario == "starting-other-request" {
        nodes.push(json!({
            "id": "other-run-request",
            "runId": "earlier-run",
            "status": "waiting",
        }));
    }
    nodes.push(json!({
        "id": root_node_id,
        "runId": run_id,
        "status": child_status,
        "startedAt": attempt_started_at,
    }));

    let mut messages = Vec::new();
    if status == "starting" || running {
        let mut message = if scenario.starts_with("running-delegated") {
            json!({ "createdBy": "agent", "creationSource": "mcp" })
        } else if resume {
            json!({ "createdBy": "agent", "creationSource": "server" })
        } else {
            json!({ "createdBy": "user" })
        };
        message["id"] = json!("message_queued_restart");
        if scenario == "starting-scheduled" {
            message["scheduledTaskId"] = json!("scheduled-task");
        }
        messages.push(message);
    }

    let mut turn_items = Vec::new();
    if scenario == "running-delegated-stopped" {
        turn_items.push(json!({
            "id": "turn_item_queued_restart_stop",
            "type": "run_interrupt_request",
            "runId": run_id,
            "nodeId": root_node_id,
            "status": "completed",
        }));
    }

    let projection = json!({
        "thread": thread,
        "runtimeRequests": runtime_requests,
        "providerTurns": provider_turns,
        "runs": [stored_run],
        "attempts": attempts,
        "nodes": nodes,
        "messages": messages,
        "turnItems": turn_items,
    });
    // Like the store, recovery state carries only provider turns that have not ended.
    let mut recovery_state = records(&projection);
    recovery_state
        .provider_turns
        .retain(|turn| turn["status"] == "running");
    let full = records(&projection);
    let stored_messages = full.messages.clone();
    let mut store = FakeStore::reading(&[thread_id], move |_| Ok(recovery_state.clone()));
    store.records = Some(Box::new(move |_| Ok(full.clone())));
    store.messages = stored_messages;
    // Three earlier restarts each cut a resend the worker had claimed.
    if scenario == "running-delegated-capped" {
        store.effects = (0..3)
            .map(|index| {
                stored_effect(
                    &format!("effect:resend:{index}"),
                    &format!("command:restart-resend:{run_id}"),
                    OrchestrationEffectRequestV2::ProviderTurnStart {
                        run_id: run_id.to_owned(),
                    },
                    OrchestrationEffectStatusV2::Pending,
                    1,
                )
            })
            .collect();
    }
    store
}

#[tokio::test]
async fn recovers_work_after_restart() {
    for scenario in [
        "queued",
        "preparing",
        "starting",
        "starting-other-request",
        "starting-own-request",
        "starting-scheduled",
        "starting-steered",
        "running",
        "running-delegated",
        "running-delegated-capped",
        "running-delegated-snoozed",
        "running-delegated-stopped",
        "running-resume",
    ] {
        let resent = scenario == "starting-scheduled" || scenario == "running-delegated";
        let terminalized = matches!(
            scenario,
            "preparing"
                | "starting-own-request"
                | "starting-steered"
                | "running-delegated-capped"
                | "running-delegated-snoozed"
                | "running-delegated-stopped"
                | "running-resume"
        );
        let store = Arc::new(restart_store(scenario));
        let summary = recovery(&store, json!({ "continueThreadsAfterServerUpdate": true }))
            .reconcile(RecoveryTrigger::Startup)
            .await
            .unwrap();
        assert_eq!(
            summary.terminalized_runs,
            usize::from(terminalized),
            "{scenario}"
        );

        let command = store.commit();
        let run_event = first(&command.events, "run.updated").expect(scenario);
        let attempt_event = first(&command.events, "run-attempt.updated");
        let node_event = first(&command.events, "node.updated");
        let expected_status = if terminalized {
            "cancelled"
        } else if resent {
            "starting"
        } else {
            "queued"
        };
        assert_eq!(run_event["status"], expected_status, "{scenario}");
        let expected_started_at = if scenario == "starting-steered" {
            json!(STEERED_STARTED_AT)
        } else {
            Value::Null
        };
        assert_eq!(
            run_event.get("startedAt"),
            Some(&expected_started_at),
            "{scenario}"
        );
        assert!(command.effects.is_empty(), "{scenario}");
        let written: Vec<OrchestrationEffectRequestV2> = store
            .writes()
            .iter()
            .flat_map(|write| requests(&write.effects))
            .collect();
        let expected_written = if resent {
            vec![OrchestrationEffectRequestV2::ProviderTurnStart {
                run_id: "run_queued_restart".to_owned(),
            }]
        } else {
            Vec::new()
        };
        assert_eq!(written, expected_written, "{scenario}");

        if terminalized {
            assert_eq!(
                attempt_event.expect(scenario)["status"],
                "cancelled",
                "{scenario}"
            );
            let node_status = node_event.and_then(|node| node["status"].as_str());
            let expected = (scenario != "starting-own-request").then_some("cancelled");
            assert_eq!(node_status, expected, "{scenario}");
        } else {
            if !resent {
                assert_eq!(run_event["queuePosition"], 1, "{scenario}");
                assert_eq!(run_event["queueHeld"], true, "{scenario}");
            }
            if scenario.starts_with("running") {
                for event in [attempt_event, node_event] {
                    let payload = event.expect(scenario);
                    assert_eq!(payload["status"], "pending", "{scenario}");
                    assert_eq!(payload.get("startedAt"), Some(&Value::Null), "{scenario}");
                }
            } else {
                assert_eq!(attempt_event, None, "{scenario}");
                assert_eq!(node_event, None, "{scenario}");
            }
        }
        // The unsent auto-resume gets a fresh request id so the limit worker sends it again.
        if scenario == "running-resume" {
            let rearmed = first(&command.events, "thread.metadata-updated").expect(scenario);
            assert_eq!(
                rearmed["limitRecovery"]["requestId"],
                json!(command.command_id),
                "{scenario}"
            );
        }
    }
}

#[tokio::test]
async fn cancels_the_complete_in_flight_subtree_and_stops_its_persisted_session_without_reopening_it()
 {
    let run_id = "run_recovery_cancel";
    let attempt_id = "attempt_recovery_cancel";
    let root_node_id = "node_recovery_cancel";
    let provider_thread_id = "provider_thread_recovery_cancel";
    let mut turn_items = vec![json!({
        "id": "turn_item_recovery_cancel",
        "runId": run_id,
        "nodeId": root_node_id,
        "status": "running",
    })];
    for kind in ["assistant_message", "reasoning", "proposed_plan"] {
        turn_items.push(json!({
            "id": format!("turn_item_recovery_cancel_{kind}"),
            "runId": run_id,
            "nodeId": root_node_id,
            "type": kind,
            "status": "running",
            "streaming": true,
        }));
    }
    let mut store = FakeStore::of(&json!({
        "thread": { "id": "thread_recovery_cancel", "providerInstanceId": "codex" },
        "providerSessions": [{
            "id": "provider_session_recovery_cancel",
            "driver": "codex",
            "providerInstanceId": "codex",
            "status": "ready",
            "extensionStatuses": [{ "key": "watch", "text": "Watching" }],
        }],
        "providerThreads": [{
            "id": provider_thread_id,
            "driver": "codex",
            "providerInstanceId": "codex",
            "status": "active",
        }],
        "providerTurns": [{
            "id": "provider_turn_recovery_cancel",
            "runAttemptId": attempt_id,
            "nodeId": root_node_id,
            "status": "running",
        }],
        "runs": [run(run_id, "starting", json!({
            "activeAttemptId": attempt_id,
            "providerThreadId": provider_thread_id,
        }))],
        "attempts": [{
            "id": attempt_id,
            "runId": run_id,
            "rootNodeId": root_node_id,
            "status": "running",
        }],
        "nodes": [{ "id": root_node_id, "runId": run_id, "status": "running" }],
        "messages": [{ "id": "message_recovery_cancel", "runId": run_id, "streaming": true }],
        "turnItems": turn_items,
    }));
    store.on_commit = Box::new(|_| Ok(2));
    let store = Arc::new(store);

    let summary = recovery(&store, json!({})).recover().await.unwrap();
    assert_eq!(summary.terminalized_runs, 1);
    assert_eq!(summary.stopped_sessions, 1);
    assert_eq!(summary.retired_effects, 2);
    let command = store.commit();
    assert_eq!(
        command.cancel_unsettled_effects.unwrap().effect_types,
        [
            "provider-session.apply-model-selection",
            "provider-session.apply-thread-title",
            "provider-turn.start",
            "provider-turn.interrupt",
            "provider-turn.steer",
            "provider-turn.restart",
            "runtime-request.respond",
        ]
    );
    let events = command.events;
    let outline: Vec<(&str, Option<&str>)> = events
        .iter()
        .map(|event| {
            (
                event["type"].as_str().unwrap(),
                event["payload"]["status"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        outline,
        [
            ("run.updated", Some("cancelled")),
            ("run-attempt.updated", Some("cancelled")),
            ("node.updated", Some("cancelled")),
            ("provider-turn.updated", Some("cancelled")),
            ("message.updated", None),
            ("turn-item.updated", Some("cancelled")),
            ("turn-item.updated", Some("cancelled")),
            ("turn-item.updated", Some("cancelled")),
            ("turn-item.updated", Some("cancelled")),
            ("turn-item.updated", Some("completed")),
            ("provider-thread.updated", Some("idle")),
            ("provider-session.updated", Some("stopped")),
        ]
    );
    assert_eq!(
        first(&events, "message.updated").unwrap()["streaming"],
        false
    );
    assert_eq!(
        first(&events, "provider-session.updated").unwrap()["extensionStatuses"],
        json!([])
    );
    let streaming: Vec<(&str, bool)> = payloads(&events, "turn-item.updated")
        .into_iter()
        .filter(|item| item.get("streaming").is_some())
        .map(|item| {
            (
                item["type"].as_str().unwrap(),
                item["streaming"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        streaming,
        [
            ("assistant_message", false),
            ("reasoning", false),
            ("proposed_plan", false),
        ]
    );
}

#[tokio::test]
async fn cancels_workflow_members_and_child_roots_without_run_ids_after_restart() {
    let parent_id = "thread_recovery_workflow_members";
    let child_id = "thread_recovery_workflow_member_child";
    let member_id = "node_recovery_workflow_member";
    let parent = json!({
        "thread": { "id": parent_id, "providerInstanceId": "claudeAgent" },
        "nodes": [{
            "id": member_id,
            "threadId": parent_id,
            "runId": null,
            "kind": "subagent",
            "status": "running",
        }],
        "subagents": [{
            "id": member_id,
            "threadId": parent_id,
            "runId": null,
            "origin": "provider_native",
            "status": "running",
            "driver": "claudeAgent",
            "providerInstanceId": "claudeAgent",
            "result": null,
        }],
    });
    let child = json!({
        "thread": { "id": child_id, "providerInstanceId": "claudeAgent" },
        "nodes": [{
            "id": "node_recovery_workflow_member_root",
            "threadId": child_id,
            "runId": null,
            "kind": "root_turn",
            "status": "running",
        }],
    });
    let store = Arc::new(FakeStore::reading(&[parent_id, child_id], move |id| {
        Ok(records(if id == parent_id { &parent } else { &child }))
    }));

    reconcile(&store).await;
    let outline: Vec<(String, String, Option<String>)> = store
        .commits()
        .iter()
        .flat_map(|command| {
            command.events.iter().map(|event| {
                (
                    command.thread_id.clone(),
                    event["type"].as_str().unwrap().to_owned(),
                    event["payload"]["status"].as_str().map(str::to_owned),
                )
            })
        })
        .collect();
    let cancelled = |thread: &str, kind: &str| {
        (
            thread.to_owned(),
            kind.to_owned(),
            Some("cancelled".to_owned()),
        )
    };
    assert_eq!(
        outline,
        [
            cancelled(parent_id, "subagent.updated"),
            cancelled(parent_id, "node.updated"),
            cancelled(child_id, "node.updated"),
        ]
    );
    assert!(store.writes().is_empty());
}

#[tokio::test]
async fn clears_persisted_pending_background_tasks_and_terminalizes_stale_background_items_on_settled_runs()
 {
    let settled_run = "run_recovery_background_settled";
    let active_run = "run_recovery_background_active";
    let attempt_id = "attempt_recovery_background_active";
    let root_node_id = "node_recovery_background_active";
    let idle_thread = "provider_thread_recovery_background_idle";
    let active_thread = "provider_thread_recovery_background_active";
    let secondary_thread = "provider_thread_recovery_background_secondary";
    let stale_item = "turn_item_recovery_background_stale";
    let active_item = "turn_item_recovery_background_active";
    let command_item = "turn_item_recovery_background_null_run";
    let subagent_item = "turn_item_recovery_background_null_subagent";
    let provider_thread = |id: &str, instance: &str, status: &str, tasks: Value| {
        json!({
            "id": id,
            "driver": "claude",
            "providerInstanceId": instance,
            "status": status,
            "pendingBackgroundTasks": tasks,
        })
    };
    let store = Arc::new(FakeStore::of(&json!({
        "thread": { "id": "thread_recovery_background", "providerInstanceId": "codex" },
        "providerSessions": [{
            "id": "provider_session_recovery_background",
            "driver": "claude",
            "providerInstanceId": "claude",
            "status": "ready",
        }],
        "providerThreads": [
            provider_thread(idle_thread, "claude", "idle", json!([
                { "taskId": "bg-settled", "description": "sleep 30", "kind": "background_task" },
            ])),
            provider_thread(active_thread, "claude", "active", json!([
                { "taskId": "bg-active", "description": "npm test", "kind": "background_task" },
            ])),
            provider_thread(secondary_thread, "claude-secondary", "idle", json!([])),
        ],
        "providerTurns": [{ "runAttemptId": attempt_id, "status": "running" }],
        "runs": [
            run(settled_run, "completed", json!({ "providerInstanceId": "claude" })),
            run(active_run, "running", json!({
                "providerInstanceId": "claude",
                "activeAttemptId": attempt_id,
            })),
        ],
        "attempts": [{
            "id": attempt_id,
            "runId": active_run,
            "rootNodeId": root_node_id,
            "status": "running",
        }],
        "nodes": [{ "id": root_node_id, "runId": active_run, "status": "running" }],
        "turnItems": [
            {
                "id": stale_item,
                "runId": settled_run,
                "nodeId": null,
                "providerThreadId": idle_thread,
                "type": "command_execution",
                "status": "running",
            },
            {
                "id": active_item,
                "runId": active_run,
                "nodeId": root_node_id,
                "providerThreadId": active_thread,
                "type": "dynamic_tool",
                "status": "running",
            },
            {
                "id": command_item,
                "runId": null,
                "nodeId": null,
                "providerThreadId": secondary_thread,
                "type": "command_execution",
                "status": "running",
            },
            {
                "id": subagent_item,
                "runId": null,
                "nodeId": null,
                "providerThreadId": secondary_thread,
                "type": "subagent",
                "status": "running",
                "providerInstanceId": "claude-subagent",
            },
        ],
    })));

    assert_eq!(reconcile(&store).await.terminalized_runs, 1);
    let events = store.commit().events;
    let cancels = cancelled_events(&events, "turn-item.updated");
    assert_eq!(cancels.len(), 4);
    let mut expected = [active_item, command_item, subagent_item, stale_item];
    expected.sort_unstable();
    assert_eq!(sorted_payload_ids(&cancels), expected);
    let instance = |id| by_payload_id(&cancels, id)["providerInstanceId"].clone();
    assert_eq!(instance(command_item), "claude-secondary");
    assert_eq!(instance(subagent_item), "claude-subagent");
    assert_eq!(instance(stale_item), "claude");

    let threads = payloads(&events, "provider-thread.updated");
    assert_eq!(threads.len(), 2);
    for thread in &threads {
        assert_eq!(thread["pendingBackgroundTasks"], json!([]));
    }
    for id in [idle_thread, active_thread] {
        let thread = threads.iter().find(|thread| thread["id"] == id).unwrap();
        assert_eq!(thread["status"], "idle", "{id}");
    }
}

#[tokio::test]
async fn terminalizes_a_leftover_nonpersistent_dynamic_tool_on_a_settled_run_after_process_loss() {
    let settled_run = "run_recovery_orphan_wait_settled";
    let provider_thread_id = "provider_thread_recovery_orphan_wait";
    let wait_item =
        "turn-item:provider:codex:native-item:exec-4669f3bb-78c9-4af1-b44e-daa340d2c538";
    let monitor_item = "turn-item:provider:codex:native-item:exec-persistent-monitor";
    let wait_node = "node_recovery_orphan_wait";
    let monitor_node = "node_recovery_persistent_monitor";
    let node = |id: &str| json!({ "id": id, "runId": settled_run, "status": "running", "kind": "tool_call" });
    let item = |id: &str, node_id: &str, tool_name: &str, input: Value| {
        json!({
            "id": id,
            "runId": settled_run,
            "nodeId": node_id,
            "providerThreadId": provider_thread_id,
            "type": "dynamic_tool",
            "status": "running",
            "toolName": tool_name,
            "input": input,
        })
    };
    let store = Arc::new(FakeStore::of(&json!({
        "thread": { "id": "thread_recovery_orphan_wait", "providerInstanceId": "codex" },
        "providerThreads": [{
            "id": provider_thread_id,
            "driver": "codex",
            "providerInstanceId": "codex",
            "status": "idle",
            "pendingBackgroundTasks": [],
        }],
        "runs": [run(settled_run, "completed", json!({}))],
        "nodes": [node(wait_node), node(monitor_node)],
        "turnItems": [
            item(wait_item, wait_node, "t3-code.t3_thread_wait", json!({
                "threadId": "thread:delegated-task:command%3Amcp%3Aaaafffab1-e811-458a-ae83-558e542c61ff%3Adelegate-task%3Areview-mobile-reconnect-opus-20260815",
                "timeoutMs": 30000,
            })),
            item(monitor_item, monitor_node, "grok.monitor", json!({
                "persistent": true,
                "command": "tail -f",
            })),
        ],
    })));

    assert_eq!(reconcile(&store).await.terminalized_runs, 0);
    let events = store.commit().events;
    let item_cancels = cancelled_events(&events, "turn-item.updated");
    assert_eq!(item_cancels.len(), 2);
    let mut expected = [wait_item, monitor_item];
    expected.sort_unstable();
    assert_eq!(sorted_payload_ids(&item_cancels), expected);
    let node_cancels = cancelled_events(&events, "node.updated");
    assert_eq!(node_cancels.len(), 2);
    let mut expected = [wait_node, monitor_node];
    expected.sort_unstable();
    assert_eq!(sorted_payload_ids(&node_cancels), expected);
}

#[tokio::test]
async fn terminalizes_the_linked_subagent_and_node_for_a_stale_subagent_item_on_a_settled_run() {
    let settled_run = "run_recovery_subagent_settled";
    let provider_thread_id = "provider_thread_recovery_subagent";
    let stale_node = "node_recovery_subagent_stale";
    let done_node = "node_recovery_subagent_done";
    let subagent = |id: &str, status: &str, result: Value| {
        json!({
            "id": id,
            "runId": settled_run,
            "origin": "provider_native",
            "driver": "claude",
            "providerInstanceId": "claude",
            "status": status,
            "result": result,
        })
    };
    let item = |id: &str, node_id: &str, status: &str| {
        json!({
            "id": id,
            "runId": settled_run,
            "nodeId": node_id,
            "providerThreadId": provider_thread_id,
            "type": "subagent",
            "status": status,
            "subagentId": node_id,
            "providerInstanceId": "claude",
        })
    };
    let store = Arc::new(FakeStore::of(&json!({
        "thread": { "id": "thread_recovery_subagent", "providerInstanceId": "codex" },
        "providerThreads": [{
            "id": provider_thread_id,
            "driver": "claude",
            "providerInstanceId": "claude",
            "status": "idle",
            "pendingBackgroundTasks": [],
        }],
        "runs": [run(settled_run, "completed", json!({ "providerInstanceId": "claude" }))],
        "nodes": [
            { "id": stale_node, "runId": settled_run, "status": "running" },
            { "id": done_node, "runId": settled_run, "status": "completed" },
        ],
        "subagents": [
            subagent(stale_node, "running", Value::Null),
            subagent(done_node, "completed", json!("done")),
        ],
        "turnItems": [
            item("turn_item_recovery_subagent_stale", stale_node, "running"),
            item("turn_item_recovery_subagent_done", done_node, "completed"),
        ],
    })));

    reconcile(&store).await;
    let events = store.commit().events;
    assert_eq!(cancelled_events(&events, "turn-item.updated").len(), 1);
    let subagents = payloads(&events, "subagent.updated");
    assert_eq!(subagents.len(), 1);
    assert_eq!(subagents[0]["id"], stale_node);
    assert_eq!(subagents[0]["status"], "cancelled");
    let nodes = payloads(&events, "node.updated");
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["id"], stale_node);
}

#[tokio::test]
async fn leaves_delegated_tasks_to_their_own_child_threads_after_process_loss() {
    let settled_run = "run_recovery_delegation_settled";
    let running_run = "run_recovery_delegation_running";
    let attempt_id = "attempt_recovery_delegation";
    let provider_thread_id = "provider_thread_recovery_delegation";
    let settled_task = "node_recovery_delegation_settled";
    let running_task = "node_recovery_delegation_running";
    let native_subagent = "node_recovery_native_subagent";
    let delegated_task = |id: &str, run_id: &str| {
        json!({
            "id": id,
            "runId": run_id,
            "origin": "app_owned",
            "childThreadId": format!("thread:delegated-task:{id}"),
            "driver": "claude",
            "providerInstanceId": "claude",
            "status": "running",
            "result": null,
        })
    };
    let subagent_item = |subagent_id: &str, run_id: &str, origin: &str| {
        let child_thread_id =
            (origin == "app_owned").then(|| format!("thread:delegated-task:{subagent_id}"));
        json!({
            "id": format!("turn_item:{subagent_id}"),
            "runId": run_id,
            "nodeId": subagent_id,
            "providerThreadId": provider_thread_id,
            "type": "subagent",
            "status": "running",
            "subagentId": subagent_id,
            "origin": origin,
            "childThreadId": child_thread_id,
            "providerInstanceId": "claude",
            "title": format!("subagent {subagent_id}"),
        })
    };
    let node = |id: &str, run_id: &str| json!({ "id": id, "runId": run_id, "status": "running", "kind": "subagent" });
    let native = spread(
        &delegated_task(native_subagent, settled_run),
        json!({ "origin": "provider_native", "childThreadId": null }),
    );
    let store = Arc::new(FakeStore::of(&json!({
        "thread": { "id": "thread_recovery_delegation", "providerInstanceId": "claude" },
        "providerThreads": [{
            "id": provider_thread_id,
            "driver": "claude",
            "providerInstanceId": "claude",
            "ownerNodeId": null,
            "status": "idle",
            "pendingBackgroundTasks": [],
        }],
        "providerTurns": [{ "runAttemptId": attempt_id, "status": "running" }],
        "runs": [
            run(settled_run, "completed", json!({
                "providerThreadId": provider_thread_id,
                "providerInstanceId": "claude",
            })),
            run(running_run, "running", json!({
                "ordinal": 2,
                "activeAttemptId": attempt_id,
                "providerThreadId": provider_thread_id,
                "providerInstanceId": "claude",
            })),
        ],
        "nodes": [
            node(settled_task, settled_run),
            node(running_task, running_run),
            node(native_subagent, settled_run),
        ],
        "subagents": [
            delegated_task(settled_task, settled_run),
            delegated_task(running_task, running_run),
            native,
        ],
        "turnItems": [
            subagent_item(settled_task, settled_run, "app_owned"),
            subagent_item(running_task, running_run, "app_owned"),
            subagent_item(native_subagent, settled_run, "provider_native"),
        ],
    })));

    reconcile(&store).await;
    let events = store.commit().events;
    let touched: Vec<&str> = events
        .iter()
        .filter_map(|event| {
            let payload = &event["payload"];
            match event["type"].as_str() {
                Some("turn-item.updated") if payload["type"] == "subagent" => {
                    payload["subagentId"].as_str()
                }
                Some("subagent.updated" | "node.updated") => payload["id"].as_str(),
                _ => None,
            }
        })
        .collect();

    assert!(
        payloads(&events, "run.updated")
            .iter()
            .any(|run| run["id"] == running_run && run["status"] == "cancelled")
    );
    assert!(!touched.contains(&settled_task));
    assert!(!touched.contains(&running_task));
    assert!(touched.contains(&native_subagent));

    let noted: Vec<Value> = payloads(&events, "run.background-work-cancelled")
        .iter()
        .flat_map(|payload| {
            payload["restartCancelledBackgroundWork"]
                .as_array()
                .unwrap()
        })
        .map(|work| work["label"].clone())
        .collect();
    assert_eq!(noted, [json!(format!("subagent {native_subagent}"))]);
}

#[tokio::test]
async fn uses_the_thread_provider_for_stale_background_work_without_provider_threads() {
    let store = Arc::new(FakeStore::of(&json!({
        "thread": {
            "id": "thread_recovery_background_no_provider_threads",
            "providerInstanceId": "codex",
        },
        "runs": [run(
            "run_recovery_background_no_provider_threads",
            "completed",
            json!({}),
        )],
        "turnItems": [{
            "id": "turn_item_recovery_background_no_provider_threads",
            "runId": null,
            "nodeId": null,
            "providerThreadId": null,
            "type": "command_execution",
            "status": "running",
        }],
    })));

    reconcile(&store).await;
    let events = store.commit().events;
    let event = events
        .iter()
        .find(|event| event["type"] == "turn-item.updated")
        .unwrap();
    assert_eq!(event["providerInstanceId"], "codex");
    assert_eq!(event["payload"]["status"], "cancelled");
}
