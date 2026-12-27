use std::sync::Arc;

use ortres_provider::provider_core::server_id_allocator::derive;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::test_support::*;
use super::*;
use crate::restart_continuation::tests::make_projection;

const EARLIER: &str = "2026-10-03T11:00:00.000Z";

async fn pass(
    store: &Arc<FakeStore>,
    trigger: RecoveryTrigger,
    settings: Value,
) -> ProviderRuntimeReconciliationSummary {
    recovery(store, settings).reconcile(trigger).await.unwrap()
}

fn continuing() -> Value {
    json!({ "continueThreadsAfterServerUpdate": true })
}

/// `(type, payload)` of each event.
fn written(events: &[Value]) -> Vec<(&str, Value)> {
    events
        .iter()
        .map(|event| (event["type"].as_str().unwrap(), event["payload"].clone()))
        .collect()
}

fn run(id: &str, ordinal: i64, status: &str, changes: Value) -> Value {
    let base = json!({
        "id": id,
        "ordinal": ordinal,
        "status": status,
        "providerInstanceId": "codex",
        "userMessageId": format!("message:{id}"),
        "activeAttemptId": format!("attempt:{id}"),
        "rootNodeId": format!("node:{id}"),
        "requestedAt": EARLIER,
        "startedAt": null,
        "completedAt": null,
    });
    spread(&base, changes)
}

fn attempt(run_id: &str, status: &str, started_at: Value) -> Value {
    json!({
        "id": format!("attempt:{run_id}"),
        "runId": run_id,
        "rootNodeId": format!("node:{run_id}"),
        "status": status,
        "startedAt": started_at,
    })
}

fn root_node(run_id: &str, status: &str, started_at: Value) -> Value {
    json!({
        "id": format!("node:{run_id}"),
        "runId": run_id,
        "status": status,
        "startedAt": started_at,
    })
}

fn user_message(run_id: &str, changes: Value) -> Value {
    let base = json!({ "id": format!("message:{run_id}"), "createdBy": "user" });
    spread(&base, changes)
}

fn prompt_item(run_id: &str, status: &str) -> Value {
    json!({
        "id": format!("item:{run_id}"),
        "runId": run_id,
        "nodeId": null,
        "type": "user_message",
        "messageId": format!("message:{run_id}"),
        "inputIntent": "turn_start",
        "status": status,
        "startedAt": EARLIER,
        "completedAt": (status == "completed").then_some(EARLIER),
        "updatedAt": EARLIER,
    })
}

fn notice(run_id: &str, title: &str, ended: &str) -> Value {
    json!({
        "id": derive::run_signal_turn_item(run_id, "server-recovery"),
        "threadId": "thread:branch",
        "runId": run_id,
        "nodeId": format!("node:{run_id}"),
        "providerThreadId": null,
        "providerTurnId": null,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": 0,
        "status": "completed",
        "title": title,
        "startedAt": NOW_ISO,
        "completedAt": NOW_ISO,
        "updatedAt": NOW_ISO,
        "type": "system_notice",
        "message": format!(
            "Cancelled because the server {ended} before the provider work completed."
        ),
    })
}

fn request(name: &str, kind: &str) -> Value {
    json!({
        "id": format!("request:{name}"),
        "nodeId": format!("node:{name}"),
        "kind": kind,
        "status": "pending",
        "responseCapability": { "type": "live", "providerSessionId": "session:lost" },
        "createdAt": EARLIER,
        "resolvedAt": null,
    })
}

fn question_node(name: &str, run_id: &Value) -> Value {
    json!({
        "id": format!("node:{name}"),
        "runId": run_id,
        "kind": "user_input_request",
        "status": "waiting",
    })
}

fn question_item(name: &str, run_id: &Value, question: &str) -> Value {
    json!({
        "id": format!("item:{name}"),
        "runId": run_id,
        "nodeId": format!("node:{name}"),
        "type": "user_input_request",
        "requestId": format!("request:{name}"),
        "status": "waiting",
        "questions": [{ "id": "color", "question": question, "options": [] }],
    })
}

fn closed(request: &Value, status: &str, ended: &str) -> Value {
    spread(
        request,
        json!({
            "status": status,
            "responseCapability": {
                "type": "not_resumable",
                "reason": format!(
                    "The server {ended} before this runtime request was resolved."
                ),
            },
            "resolvedAt": NOW_ISO,
        }),
    )
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:2438
#[tokio::test]
async fn recovers_only_reconstructable_user_questions_and_keeps_their_cards_pending() {
    for (row, trigger, with_run, status, ended) in [
        (
            "startup with a run",
            RecoveryTrigger::Startup,
            true,
            "expired",
            "restarted",
        ),
        (
            "shutdown without a run",
            RecoveryTrigger::Shutdown,
            false,
            "cancelled",
            "shut down",
        ),
    ] {
        let run_id = if with_run {
            json!("run:asking")
        } else {
            Value::Null
        };
        let question = request("question", "user_input");
        let unanswerable = [
            request("approval", "command"),
            request("missing-item", "user_input"),
            request("blank", "user_input"),
        ];
        let mut nodes = vec![
            question_node("question", &run_id),
            question_node("approval", &run_id),
            question_node("missing-item", &run_id),
            question_node("blank", &run_id),
        ];
        let mut projection = json!({
            "thread": { "id": "thread:branch", "providerInstanceId": "codex" },
            "runtimeRequests": [question, unanswerable[0], unanswerable[1], unanswerable[2]],
            "turnItems": [
                question_item("question", &run_id, "Which color?"),
                question_item("blank", &run_id, " \n\t "),
            ],
        });
        if with_run {
            projection["runs"] = json!([run(
                "run:asking",
                1,
                "running",
                json!({ "startedAt": EARLIER }),
            )]);
            projection["attempts"] = json!([attempt("run:asking", "running", json!(EARLIER))]);
            projection["providerTurns"] =
                json!([{ "runAttemptId": "attempt:run:asking", "status": "running" }]);
            nodes.push(root_node("run:asking", "running", json!(EARLIER)));
        }
        projection["nodes"] = json!(nodes);
        let store = Arc::new(FakeStore::of(&projection));

        let summary = pass(&store, trigger, json!({})).await;

        assert_eq!(summary.closed_requests, 3, "{row}");
        assert_eq!(summary.terminalized_runs, usize::from(with_run), "{row}");
        let events = store.commit().events;
        let by_message = spread(
            &question,
            json!({ "responseCapability": { "type": "message" } }),
        );
        let mut expected = vec![by_message];
        expected.extend(
            unanswerable
                .iter()
                .map(|request| closed(request, status, ended)),
        );
        let requests: Vec<Value> = payloads(&events, "runtime-request.updated")
            .into_iter()
            .cloned()
            .collect();
        assert_eq!(requests, expected, "{row}");
        let node_ids: Vec<&Value> = payloads(&events, "node.updated")
            .into_iter()
            .map(|node| &node["id"])
            .collect();
        let items = payloads(&events, "turn-item.updated");
        let item_ids: Vec<&Value> = items.iter().map(|item| &item["id"]).collect();
        if with_run {
            assert_eq!(
                node_ids,
                [
                    "node:approval",
                    "node:missing-item",
                    "node:blank",
                    "node:run:asking",
                ],
                "{row}"
            );
            let notice = notice("run:asking", "Server restarted", ended);
            assert_eq!(item_ids, [&json!("item:blank"), &notice["id"]], "{row}");
            assert_eq!(items[1], &notice, "{row}");
        } else {
            assert_eq!(node_ids, Vec::<&Value>::new(), "{row}");
            assert_eq!(item_ids, Vec::<&Value>::new(), "{row}");
        }

        // A provider-native subagent thread accepts no message, so its question cannot be kept.
        let native_question = request("native", "user_input");
        let native = Arc::new(FakeStore::of(&json!({
            "thread": {
                "id": "thread:native",
                "providerInstanceId": "codex",
                "creationSource": "provider",
                "lineage": {
                    "parentThreadId": "thread:branch",
                    "rootThreadId": "thread:branch",
                    "relationshipToParent": "subagent",
                },
            },
            "runtimeRequests": [native_question],
            "nodes": [question_node("native", &Value::Null)],
            "turnItems": [question_item("native", &Value::Null, "Which color?")],
        })));

        let summary = pass(&native, trigger, json!({})).await;

        assert_eq!(summary.closed_requests, 1, "{row}");
        let events = native.commit().events;
        assert_eq!(
            payloads(&events, "runtime-request.updated"),
            [&closed(&native_question, status, ended)],
            "{row}"
        );
    }
}

// apps/server/src/orchestration-v2/ProjectionRecovery.test.ts:141
#[tokio::test]
async fn cancels_queued_buffered_wakes_and_holds_durable_messages() {
    let notification = json!({
        "source": { "kind": "background_task" },
        "outcome": "updated",
        "summary": "Background activity updated",
    });
    for trigger in [RecoveryTrigger::Startup, RecoveryTrigger::Shutdown] {
        for kind in ["buffered", "user", "notification", "delegated"] {
            let row = format!("{} {kind}", trigger.as_str());
            let buffered = kind == "buffered";
            let mut message = user_message(
                "run:queued",
                json!({
                    "createdBy": if kind == "user" { "user" } else { "agent" },
                    "creationSource": if buffered { "provider" } else { "server" },
                }),
            );
            if buffered || kind == "notification" {
                message["notification"] = notification.clone();
            }
            if kind == "delegated" {
                message["delegatedCompletion"] = json!({
                    "parentRunId": "run:queued",
                    "generation": 1,
                    "taskIds": [],
                });
            }
            let queued = run("run:queued", 1, "queued", json!({ "queuePosition": 1 }));
            let store = Arc::new(FakeStore::of(&json!({
                "thread": { "id": "thread:branch", "providerInstanceId": "codex" },
                "runs": [
                    queued,
                    run("run:done", 2, "completed", json!({ "completedAt": EARLIER })),
                ],
                "messages": [message],
            })));

            let summary = pass(&store, trigger, json!({})).await;

            let expected = if buffered {
                json!({ "status": "cancelled", "completedAt": NOW_ISO, "queuePosition": null })
            } else {
                json!({ "status": "queued", "queueHeld": true })
            };
            assert_eq!(summary.terminalized_runs, usize::from(buffered), "{row}");
            assert_eq!(
                written(&store.commit().events),
                [("run.updated", spread(&queued, expected))],
                "{row}"
            );
        }
    }
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:11460
#[tokio::test]
async fn preserves_and_holds_queued_messages_until_explicitly_resumed() {
    for (row, trigger, started) in [
        ("startup started", RecoveryTrigger::Startup, true),
        ("shutdown started", RecoveryTrigger::Shutdown, true),
        ("startup not started", RecoveryTrigger::Startup, false),
        ("shutdown not started", RecoveryTrigger::Shutdown, false),
    ] {
        let source = run("run:active", 1, "running", json!({ "startedAt": EARLIER }));
        let first = run("run:first", 2, "queued", json!({ "queuePosition": 1 }));
        let second = run("run:second", 3, "queued", json!({ "queuePosition": 2 }));
        let source_attempt = attempt("run:active", "running", json!(EARLIER));
        let source_node = root_node("run:active", "running", json!(EARLIER));
        let turn = json!({
            "id": "turn:active",
            "nodeId": "node:run:active",
            "runAttemptId": "attempt:run:active",
            "status": "running",
        });
        let item = prompt_item("run:active", "completed");
        let store = Arc::new(FakeStore::of(&json!({
            "thread": { "id": "thread:branch", "providerInstanceId": "codex" },
            "runs": [source, first, second],
            "attempts": [
                source_attempt,
                attempt("run:first", "pending", Value::Null),
                attempt("run:second", "pending", Value::Null),
            ],
            "nodes": [
                source_node,
                root_node("run:first", "pending", Value::Null),
                root_node("run:second", "pending", Value::Null),
            ],
            "providerTurns": if started { json!([turn]) } else { json!([]) },
            "messages": [
                user_message("run:active", json!({})),
                user_message("run:first", json!({})),
                user_message("run:second", json!({})),
            ],
            "turnItems": [item],
        })));

        let summary = pass(&store, trigger, json!({})).await;

        let events = store.commit().events;
        assert_eq!(summary.terminalized_runs, usize::from(started), "{row}");
        let expected = if started {
            let ended = json!({ "status": "cancelled", "completedAt": NOW_ISO });
            let (title, verb) = match trigger {
                RecoveryTrigger::Startup => ("Server restarted", "restarted"),
                RecoveryTrigger::Shutdown => ("Server shut down", "shut down"),
            };
            let held = json!({ "status": "queued", "queueHeld": true });
            vec![
                ("run.updated", spread(&first, held.clone())),
                ("run.updated", spread(&second, held)),
                (
                    "run.updated",
                    spread(
                        &spread(&source, ended.clone()),
                        json!({ "queuePosition": null }),
                    ),
                ),
                (
                    "run-attempt.updated",
                    spread(&source_attempt, ended.clone()),
                ),
                ("node.updated", spread(&source_node, ended.clone())),
                ("provider-turn.updated", spread(&turn, ended)),
                ("turn-item.updated", notice("run:active", title, verb)),
            ]
        } else {
            let pending = json!({ "status": "pending", "startedAt": null });
            let held = |position: i64| json!({ "status": "queued", "queueHeld": true, "queuePosition": position });
            let requeued = json!({
                "inputIntent": "queued_turn",
                "status": "pending",
                "startedAt": null,
                "completedAt": null,
                "updatedAt": NOW_ISO,
            });
            let unstarted = spread(&source, json!({ "startedAt": null }));
            vec![
                (
                    "run-attempt.updated",
                    spread(&source_attempt, pending.clone()),
                ),
                ("node.updated", spread(&source_node, pending)),
                ("turn-item.updated", spread(&item, requeued)),
                ("run.updated", spread(&unstarted, held(1))),
                ("run.updated", spread(&first, held(2))),
                ("run.updated", spread(&second, held(3))),
            ]
        };
        assert_eq!(written(&events), expected, "{row}");
    }
}

#[tokio::test]
async fn holds_queued_runs_in_their_delivery_order() {
    let queued = |id: &str, ordinal: i64, position: i64, requested_at: &str| {
        run(
            id,
            ordinal,
            "queued",
            json!({ "queuePosition": position, "requestedAt": requested_at }),
        )
    };
    let source = run("run:unstarted", 1, "starting", json!({}));
    let third = queued("run:third", 2, 3, "2026-10-03T11:03:00.000Z");
    let completion = queued("run:completion", 3, 4, "2026-10-03T11:02:00.000Z");
    let first = queued("run:first", 4, 1, "2026-10-03T11:04:00.000Z");
    let store = Arc::new(FakeStore::of(&json!({
        "thread": { "id": "thread:branch", "providerInstanceId": "codex" },
        "runs": [source, third, completion, first],
        "messages": [
            user_message("run:unstarted", json!({})),
            user_message("run:third", json!({})),
            user_message("run:completion", json!({
                "createdBy": "agent",
                "delegatedCompletion": {
                    "parentRunId": "run:unstarted",
                    "generation": 1,
                    "taskIds": [],
                },
            })),
            user_message("run:first", json!({})),
        ],
    })));

    pass(&store, RecoveryTrigger::Startup, json!({})).await;

    let held = |run: &Value, position: i64| {
        spread(
            run,
            json!({ "status": "queued", "queueHeld": true, "queuePosition": position }),
        )
    };
    assert_eq!(
        written(&store.commit().events),
        [
            ("run.updated", held(&source, 1)),
            ("run.updated", held(&completion, 2)),
            ("run.updated", held(&first, 3)),
            ("run.updated", held(&third, 4)),
        ]
    );
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:13972
#[tokio::test]
async fn hides_the_prompt_of_an_unsent_auto_resume() {
    for (row, status) in [("active item", "running"), ("completed item", "completed")] {
        let limit_recovery = json!({
            "runId": "run:limited",
            "resetAt": "2026-10-03T11:59:00.000Z",
            "autoResume": true,
            "requestId": "command:spent",
        });
        let thread = json!({
            "id": "thread:branch",
            "providerInstanceId": "codex",
            "limitRecovery": limit_recovery,
            "updatedAt": EARLIER,
        });
        let resume = run(
            "run:resume",
            2,
            "starting",
            json!({ "usageLimitContinuationOfRunId": "run:limited" }),
        );
        let item = prompt_item("run:resume", status);
        let store = Arc::new(FakeStore::of(&json!({
            "thread": thread,
            "runs": [resume],
            "messages": [user_message(
                "run:resume",
                json!({ "createdBy": "agent", "creationSource": "server" }),
            )],
            "turnItems": [item],
        })));

        let summary = pass(&store, RecoveryTrigger::Startup, json!({})).await;

        assert_eq!(summary.terminalized_runs, 1, "{row}");
        let commit = store.commit();
        let rearmed = spread(
            &thread,
            json!({
                "limitRecovery": spread(
                    &limit_recovery,
                    json!({ "requestId": commit.command_id }),
                ),
                "updatedAt": NOW_ISO,
            }),
        );
        let mut hidden = spread(
            &item,
            json!({ "inputIntent": "queued_turn", "updatedAt": NOW_ISO }),
        );
        if status == "running" {
            hidden = spread(
                &hidden,
                json!({ "status": "cancelled", "completedAt": NOW_ISO }),
            );
        }
        let cancelled = spread(
            &resume,
            json!({ "status": "cancelled", "completedAt": NOW_ISO, "queuePosition": null }),
        );
        assert_eq!(
            written(&commit.events),
            [
                ("thread.metadata-updated", rearmed),
                ("turn-item.updated", hidden),
                ("run.updated", cancelled),
            ],
            "{row}"
        );
    }
}

#[tokio::test]
async fn a_team_session_is_recovered_but_never_continued() {
    for (row, team) in [("team session", true), ("ordinary thread", false)] {
        let tags = if team {
            json!(["agents-team-session"])
        } else {
            json!([])
        };

        let mut running = make_projection();
        running["thread"]["tags"] = tags.clone();
        let store = Arc::new(FakeStore::of(&running));
        let summary = pass(&store, RecoveryTrigger::Startup, continuing()).await;
        assert_eq!(summary.terminalized_runs, 1, "{row}");
        let commit = store.commit();
        let cancelled = spread(
            &running["runs"][0],
            json!({ "status": "cancelled", "completedAt": NOW_ISO, "queuePosition": null }),
        );
        assert_eq!(
            payloads(&commit.events, "run.updated"),
            [&cancelled],
            "{row}"
        );
        let expected = if team {
            Vec::new()
        } else {
            vec![continue_request("run:restart", 1)]
        };
        assert_eq!(requests(&commit.effects), expected, "{row}");

        let store = Arc::new(FakeStore::of(&json!({
            "thread": { "id": "thread:branch", "providerInstanceId": "codex", "tags": tags },
            "runs": [run("run:scheduled", 1, "starting", json!({}))],
            "messages": [user_message(
                "run:scheduled",
                json!({ "scheduledTaskId": "scheduled-task" }),
            )],
        })));
        let summary = pass(&store, RecoveryTrigger::Startup, continuing()).await;
        assert_eq!(summary.terminalized_runs, usize::from(team), "{row}");
        let resent: Vec<OrchestrationEffectRequestV2> = store
            .writes()
            .iter()
            .flat_map(|write| requests(&write.effects))
            .collect();
        let expected = if team {
            Vec::new()
        } else {
            vec![OrchestrationEffectRequestV2::ProviderTurnStart {
                run_id: "run:scheduled".to_owned(),
            }]
        };
        assert_eq!(resent, expected, "{row}");

        let store = Arc::new(FakeStore::of(&running));
        recovery(&store, continuing())
            .prepare_for_shutdown()
            .await
            .unwrap();
        let prepared: Vec<OrchestrationEffectRequestV2> = store
            .writes()
            .iter()
            .flat_map(|write| requests(&write.effects))
            .collect();
        let expected = if team {
            Vec::new()
        } else {
            vec![continue_request("run:restart", 0)]
        };
        assert_eq!(prepared, expected, "{row}");
        assert_eq!(store.writes().len(), usize::from(!team), "{row}");
        assert!(store.commits().is_empty(), "{row}");
    }
}
