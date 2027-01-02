#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::Ordering;

use crate::orchestrator::prelude::*;
use crate::orchestrator::world::services::provider;
use crate::orchestrator::world::{World, WorldOptions, codex, create, message, on};

/// The session that a live request waits in.
const SESSION: &str = "session";

/// Thread `a` without a run, on a provider that is enabled.
pub(in crate::orchestrator::steer) async fn idle() -> World {
    let enabled = json!({"codex": {"driver": "codex", "enabled": true}});
    let world = World::with(WorldOptions {
        settings: json!({"providerInstances": enabled}),
        ..WorldOptions::default()
    })
    .await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world
}

/// Stores a session of thread `a` as attached.
pub(in crate::orchestrator::steer) async fn attach(world: &World) {
    let now = world.iso();
    let event = json!({
        "type": "provider-session.attached",
        "threadId": "a",
        "payload": {
            "id": SESSION,
            "driver": "codex",
            "providerInstanceId": "codex",
            "status": "ready",
            "cwd": "/work/p",
            "model": "gpt-5.4",
            "capabilities": provider("codex").unwrap()["capabilities"],
            "createdAt": now,
            "updatedAt": now,
            "lastError": null,
        },
    });
    world.write(vec![event]).await;
}

pub(in crate::orchestrator::steer) fn live() -> Value {
    json!({"type": "live", "providerSessionId": SESSION})
}

/// `seedPendingQuestion`'s questions.
fn questions() -> Value {
    json!([
        {"id": "color", "header": "Color", "question": "Which color?", "options": []},
        {
            "id": "sizes",
            "header": "Sizes",
            "question": "Which sizes?",
            "options": [],
            "multiSelect": true,
        },
        {
            "id": "note",
            "header": "Note",
            "question": "Anything else?",
            "options": [],
            "required": false,
        },
    ])
}

/// Stores the pending question `id` of thread `a` with its node and its item, outside of any run
/// unless `run_id` names one.
pub(in crate::orchestrator::steer) async fn ask(
    world: &World,
    id: &str,
    run_id: Value,
    capability: Value,
) {
    let now = world.iso();
    let node_id = format!("node:{id}");
    let node = json!({
        "id": node_id,
        "threadId": "a",
        "runId": run_id,
        "parentNodeId": null,
        "rootNodeId": node_id,
        "kind": "user_input_request",
        "status": "waiting",
        "countsForRun": false,
        "providerThreadId": null,
        "providerTurnId": null,
        "nativeItemRef": null,
        "runtimeRequestId": id,
        "checkpointScopeId": null,
        "startedAt": now,
        "completedAt": null,
    });
    let item = json!({
        "id": format!("item:{id}"),
        "type": "user_input_request",
        "threadId": "a",
        "runId": run_id,
        "nodeId": node_id,
        "providerThreadId": null,
        "providerTurnId": null,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": 1,
        "status": "waiting",
        "title": null,
        "startedAt": now,
        "completedAt": null,
        "updatedAt": now,
        "requestId": id,
        "questions": questions(),
    });
    let of_node = |event_type: &str, payload: Value| json!({"type": event_type, "threadId": "a", "nodeId": node_id, "payload": payload});
    world
        .write(vec![
            of_node("node.updated", node),
            of_node("turn-item.updated", item),
        ])
        .await;
    request(world, id, json!({"responseCapability": capability})).await;
}

/// Stores a pending request `id` of thread `a`, a question unless `fields` says otherwise.
pub(in crate::orchestrator::steer) async fn request(world: &World, id: &str, fields: Value) {
    let request = json!({
        "id": id,
        "nodeId": format!("node:{id}"),
        "providerTurnId": null,
        "nativeRequestRef": null,
        "kind": "user_input",
        "status": "pending",
        "createdAt": world.iso(),
        "resolvedAt": null,
    });
    let event = json!({
        "type": "runtime-request.updated",
        "threadId": "a",
        "nodeId": request["nodeId"],
        "payload": spread(&request, fields),
    });
    world.write(vec![event]).await;
}

/// Stores thread `a` with other `fields`.
async fn change_thread(world: &World, fields: Value) {
    let event = json!({
        "type": "thread.metadata-updated",
        "threadId": "a",
        "payload": spread(&world.thread("a").await, fields),
    });
    world.write(vec![event]).await;
}

/// The command `answer:<name>` that answers `request_id` of thread `a`.
fn respond(name: &str, request_id: &str, fields: Value) -> Value {
    let command = json!({"commandId": format!("answer:{name}"), "requestId": request_id});
    on("a", "runtime-request.respond", spread(&command, fields))
}

/// The record with this id in `records` of thread `a`.
pub(in crate::orchestrator::steer) async fn stored(
    world: &World,
    records: &str,
    id: &str,
) -> Value {
    let projection = world.projection("a").await;
    find(list(&projection, records), Some(id)).unwrap().clone()
}

/// What the effects of a command ask for.
async fn requests(world: &World, command_id: &str) -> Vec<Value> {
    let effects = world.effects(command_id).await;
    let requests = effects.iter().map(|effect| json!(effect.request));
    requests.collect()
}

/// The cause of the error that `command` ends with. It must leave thread `a` and the outbox alone.
pub(in crate::orchestrator::steer) async fn refusal(world: &World, command: &Value) -> String {
    let before = (world.projection("a").await, world.sequence("a").await);
    let refused = world.refused(command).await;
    assert_eq!(refused.tag(), "OrchestratorDispatchError");
    let after = (world.projection("a").await, world.sequence("a").await);
    assert_eq!(after, before);
    assert_eq!(world.effects(command_id(command)).await.len(), 0);
    refused.cause().unwrap().to_string()
}

#[tokio::test]
async fn an_unknown_question_id_is_refused_and_the_question_stays_open() {
    let world = idle().await;
    attach(&world).await;
    ask(&world, "open-question", json!(null), live()).await;
    let command = respond(
        "unknown",
        "open-question",
        json!({"answers": {"not-asked": "Blue"}}),
    );
    let cause = refusal(&world, &command).await;
    assert!(
        cause.contains("No question has the id \"not-asked\""),
        "{cause}"
    );
    let request = stored(&world, "runtimeRequests", "open-question").await;
    assert_eq!(request["status"], "pending");
}

#[tokio::test]
async fn records_approval_feedback_and_targets_only_its_runtime_request_without_dispatching_a_parent_turn()
 {
    let world = idle().await;
    attach(&world).await;
    for (name, supports_feedback) in [("child", true), ("other", false)] {
        let capability = spread(&live(), json!({"supportsFeedback": supports_feedback}));
        let fields = json!({"kind": "command", "responseCapability": capability});
        request(&world, name, fields).await;
    }
    let feedback = "Run it in a safer manner.";
    for (index, (request_id, decision, feedback)) in [
        ("other", "decline", feedback),
        ("child", "accept", feedback),
        ("child", "decline", "  "),
    ]
    .into_iter()
    .enumerate()
    {
        let invalid = json!({"decision": decision, "feedback": feedback});
        assert_eq!(
            refusal(&world, &respond(&index.to_string(), request_id, invalid)).await,
            "Feedback requires a live approval that supports it and a decline decision."
        );
    }
    let answer = json!({"decision": "decline", "feedback": feedback});
    let command = respond("feedback", "child", answer);
    world.dispatch(&command).await.unwrap();

    let projection = world.projection("a").await;
    let child = stored(&world, "runtimeRequests", "child").await;
    assert_eq!(child["feedback"], feedback);
    let other = stored(&world, "runtimeRequests", "other").await;
    assert_eq!(other["status"], "pending");
    let messages = list(&projection, "messages");
    assert_eq!(messages.last().unwrap()["text"], feedback);
    let mut visible = list(&projection, "visibleTurnItems").iter();
    assert!(visible.any(|row| {
        row["item"]["type"] == "user_message"
            && row["item"]["messageId"] == "approval-feedback:child"
            && row["item"]["text"] == feedback
    }));
    assert_eq!(projection["runs"], json!([]));
    assert_eq!(
        requests(&world, "answer:feedback").await,
        [json!({
            "type": "runtime-request.respond",
            "providerSessionId": SESSION,
            "requestId": "child",
            "decision": "decline",
            "feedback": feedback,
        })]
    );
}

/// The live answers; `thread_user_input_dismiss` has the dismissal of this case.
#[tokio::test]
async fn dispatches_metadata_queue_resume_and_request_controls_without_hydrating_unrelated_history()
{
    let world = idle().await;
    world
        .sql(
            "INSERT INTO orchestration_v2_projection_messages
             (message_id, thread_id, run_id, node_id, role, streaming, created_at, updated_at, payload_json)
             VALUES ('obsolete', 'a', NULL, NULL, 'assistant', 0, 'now', 'now', '{\"obsolete\":true}')",
        )
        .await;
    attach(&world).await;
    ask(&world, "live", Value::Null, live()).await;
    let store = &world.orchestrator.orchestrator.projection_store;
    let pending = store.get_runtime_request("a", "live").await.unwrap();
    let answers = json!({"color": "Blue", "sizes": ["Red"], "note": {"answers": ["Green"]}});
    let sequence = world.sequence("a").await;
    for (index, (invalid, problem)) in [
        (
            json!(null),
            "Expected string | array | object\n  at [\"invalid\"]",
        ),
        (
            json!(42),
            "Expected string | array | object\n  at [\"invalid\"]",
        ),
        (
            json!({"choice": "Blue"}),
            "Missing key\n  at [\"invalid\"][\"answers\"]",
        ),
        (
            json!(["Blue", 42]),
            "Expected string\n  at [\"invalid\"][1]",
        ),
        (
            json!({"answers": [42]}),
            "Expected string\n  at [\"invalid\"][\"answers\"][0]",
        ),
        (
            json!({"answers": "Blue"}),
            "Expected array\n  at [\"invalid\"][\"answers\"]",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let answers = spread(&answers, json!({"invalid": invalid}));
        let command = respond(&index.to_string(), "live", json!({"answers": answers}));
        let refused = world.refused(&command).await;
        assert_eq!(refused.cause().unwrap().to_string(), problem);
        assert_eq!(
            store.get_runtime_request("a", "live").await.unwrap(),
            pending
        );
        assert_eq!(world.sequence("a").await, sequence);
        assert_eq!(world.effects(command_id(&command)).await.len(), 0);
    }

    let thread = store.get_thread("a").await.unwrap();
    let snoozed = json!({"snoozedUntil": "2099-07-25T09:00:00.000Z", "snoozedAt": world.iso()});
    let event = json!({
        "type": "thread.snoozed",
        "threadId": "a",
        "payload": spread(&thread, snoozed),
    });
    world.write(vec![event]).await;
    let command = respond("live", "live", json!({"answers": answers}));
    world.dispatch(&command).await.unwrap();

    let normalized = json!({"color": "Blue", "sizes": ["Red"], "note": ["Green"]});
    let response = store.get_runtime_response_context("a", "live").await;
    let response = response.unwrap();
    let request = response.request.unwrap();
    assert_eq!(request["status"], "resolved");
    assert_eq!(request["answers"], normalized);
    assert_eq!(response.node.unwrap()["status"], "completed");
    let item = response.item.unwrap();
    assert_eq!(item["status"], "completed");
    assert_eq!(item["questionAnswer"]["answers"], normalized);
    let thread = store.get_thread("a").await.unwrap();
    assert_eq!(thread["snoozedUntil"], Value::Null);
    assert_eq!(thread["snoozedAt"], Value::Null);
    assert_eq!(
        requests(&world, "answer:live").await,
        [json!({
            "type": "runtime-request.respond",
            "providerSessionId": SESSION,
            "requestId": "live",
            "answers": normalized,
        })]
    );
}

/// The answer to a question that recovery left to a message, in a thread whose run it cancelled and
/// in one without a run.
#[tokio::test]
async fn recovers_only_reconstructable_user_questions_and_keeps_their_cards_pending() {
    for has_run in [true, false] {
        let world = idle().await;
        let mut run_id = Value::Null;
        if has_run {
            world.dispatch(&message("a", "1", json!({}))).await.unwrap();
            run_id = world.run("a", 1).await["id"].clone();
        }
        ask(&world, "question", run_id, json!({"type": "message"})).await;
        if has_run {
            world.ended("a", 1, "cancelled").await;
        }
        let answers = json!({"color": "Blue", "sizes": ["Small", "Large"]});
        let command = respond("recovered", "question", json!({"answers": answers}));
        world.dispatch(&command).await.unwrap();

        let answered = world.projection("a").await;
        let status = |records: &str, id: &str| {
            find(list(&answered, records), Some(id)).unwrap()["status"].clone()
        };
        assert_eq!(status("runtimeRequests", "question"), "resolved");
        assert_eq!(status("nodes", "node:question"), "completed");
        assert_eq!(status("turnItems", "item:question"), "completed");
        let runs = list(&answered, "runs");
        assert_eq!(runs.len(), usize::from(has_run) + 1);
        let sent = list(&answered, "messages").last().unwrap();
        assert_eq!(sent["runId"], runs.last().unwrap()["id"]);
        assert_eq!(
            sent["text"],
            "Which color?\nBlue\n\nWhich sizes?\nSmall, Large"
        );
        let requests = requests(&world, "answer:recovered").await;
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["type"], "provider-turn.start");
    }
}

#[tokio::test]
async fn answers_an_async_question_after_its_provider_exits_and_commits_the_answer_once() {
    let world = idle().await;
    ask(&world, "question", Value::Null, json!({"type": "message"})).await;
    for (index, answers) in [
        json!({"color": " ", "sizes": ["Small"]}),
        json!({"color": "Blue", "sizes": ["Small", " "]}),
        json!({"color": "Blue", "sizes": ["Small"], "extra": " "}),
    ]
    .into_iter()
    .enumerate()
    {
        let invalid = respond(&index.to_string(), "question", json!({"answers": answers}));
        assert_eq!(refusal(&world, &invalid).await, super::ANSWER_EACH_QUESTION);
    }

    let answers = json!({"color": "  Blue  ", "sizes": [], "note": ""});
    let command = respond("once", "question", json!({"answers": answers}));
    let accepted = world.dispatch(&command).await.unwrap();
    let repeated = world.dispatch(&command).await.unwrap();
    assert_eq!(repeated.sequence, accepted.sequence);
    let answered = world.projection("a").await;
    let request = stored(&world, "runtimeRequests", "question").await;
    assert_eq!(request["status"], "resolved");
    assert_eq!(request["answers"], answers);
    let node = stored(&world, "nodes", "node:question").await;
    assert_eq!(node["status"], "completed");
    let item = stored(&world, "turnItems", "item:question").await;
    assert_eq!(item["status"], "completed");
    assert_eq!(
        item["questionAnswer"],
        json!({
            "requestId": "question",
            "answers": answers,
            "attachmentsByQuestionId": {},
            "questionTextById": {
                "color": "Which color?",
                "sizes": "Which sizes?",
                "note": "Anything else?",
            },
        })
    );
    let messages = list(&answered, "messages");
    assert_eq!(messages.len(), 1);
    assert_eq!(
        messages[0]["text"],
        "Which color?\nBlue\n\nWhich sizes?\nNone selected"
    );
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(list(&answered, "runs").len(), 1);
    let requests = requests(&world, "answer:once").await;
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["type"], "provider-turn.start");

    let duplicate = respond("duplicate", "question", json!({"answers": answers}));
    assert_eq!(
        refusal(&world, &duplicate).await,
        "Runtime request question is resolved."
    );
}

fn image(id: &str) -> Value {
    json!({"type": "image", "id": id, "name": "a.png", "mimeType": "image/png", "sizeBytes": 3})
}

#[tokio::test]
async fn sends_an_async_answers_files_as_attachments_on_the_answer_message() {
    let world = idle().await;
    ask(&world, "question", Value::Null, json!({"type": "message"})).await;
    let answer = json!({
        "answers": {"color": "", "sizes": ["Small"], "note": ""},
        "attachmentsByQuestionId": {"color": [image("screen")]},
    });
    world
        .dispatch(&respond("files", "question", answer))
        .await
        .unwrap();
    let answered = world.projection("a").await;
    let messages = list(&answered, "messages");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["text"], "Which color?\n\nWhich sizes?\nSmall");
    assert_eq!(messages[0]["attachments"], json!([image("screen")]));
}

/// `Object.values` lists the files of question `2` before those of `10` and of `color`.
#[tokio::test]
async fn the_files_of_an_answer_are_in_the_order_that_javascript_lists_its_questions() {
    let world = idle().await;
    ask(&world, "question", Value::Null, json!({"type": "message"})).await;
    let answer = json!({
        "answers": {"color": "Blue", "sizes": []},
        "attachmentsByQuestionId": {
            "color": [image("third")],
            "10": [image("second")],
            "2": [image("first")],
        },
    });
    world
        .dispatch(&respond("files", "question", answer))
        .await
        .unwrap();
    let answered = world.projection("a").await;
    let files = list(&list(&answered, "messages")[0], "attachments");
    let ids: Vec<&str> = files.iter().filter_map(|file| text(file, "id")).collect();
    assert_eq!(ids, ["first", "second", "third"]);
}

#[tokio::test]
async fn keeps_a_snooze_when_a_live_question_is_cancelled_or_an_approval_is_answered() {
    for (kind, decision, status) in [
        ("user_input", "cancel", "cancelled"),
        ("command", "accept", "completed"),
        ("command", "acceptForSession", "completed"),
        ("command", "acceptAlways", "completed"),
    ] {
        let world = idle().await;
        let snoozed = json!({
            "snoozedUntil": "2099-07-25T09:00:00.000Z",
            "snoozedAt": world.iso(),
        });
        change_thread(&world, snoozed.clone()).await;
        attach(&world).await;
        ask(&world, "live", Value::Null, live()).await;
        let fields = json!({"kind": kind, "responseCapability": live()});
        request(&world, "live", fields).await;
        let command = respond("live", "live", json!({"decision": decision}));
        world.dispatch(&command).await.unwrap();

        let thread = world.thread("a").await;
        assert_eq!(thread["snoozedUntil"], snoozed["snoozedUntil"]);
        assert_eq!(thread["snoozedAt"], snoozed["snoozedAt"]);
        let request = stored(&world, "runtimeRequests", "live").await;
        assert_eq!(request["status"], "resolved");
        assert_eq!(request["decision"], decision);
        let node = stored(&world, "nodes", "node:live").await;
        assert_eq!(node["status"], status);
        let requests = requests(&world, "answer:live").await;
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["type"], "runtime-request.respond");
        assert_eq!(requests[0]["decision"], decision);
    }
}

/// A turn of thread `a` that asks for the approval `question`, and the thread's mode lowered since.
/// The `startedModes` of the turn's attempt are null for one from before they were stored.
async fn asked_by_a_turn(started_modes: Value) -> World {
    let world = idle().await;
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    world.attached("a", 1, json!({})).await;
    let run = world.running("a", 1).await;
    if !started_modes.is_null() {
        let attempt_id = text(&run, "activeAttemptId").unwrap();
        let attempt = stored(&world, "attempts", attempt_id).await;
        let event = json!({
            "type": "run-attempt.updated",
            "threadId": "a",
            "runId": run["id"],
            "nodeId": run["rootNodeId"],
            "payload": spread(&attempt, json!({"startedModes": started_modes})),
        });
        world.write(vec![event]).await;
    }
    attach(&world).await;
    let fields = json!({
        "nodeId": run["rootNodeId"],
        "kind": "command",
        "responseCapability": live(),
    });
    request(&world, "question", fields).await;
    change_thread(&world, json!({"runtimeMode": "approval-required"})).await;
    world
}

#[tokio::test]
async fn refuses_a_limited_callers_answer_to_a_turn_started_above_its_limit() {
    let supervised = json!({"runtimeMode": "approval-required", "interactionMode": "default"});
    let full_access = json!({"runtimeMode": "full-access", "interactionMode": "default"});
    for started_modes in [Value::Null, full_access] {
        let world = asked_by_a_turn(started_modes).await;
        let answer = respond("limited", "question", json!({"decision": "accept"}));
        let refused = world.dispatch_limited(&supervised, &answer).await;
        let OrchestratorError::ThreadAboveModeLimit { runtime_mode, .. } = refused.unwrap_err()
        else {
            panic!("the turn that asked has full access");
        };
        assert_eq!(json!(runtime_mode), "full-access");
        let pending = stored(&world, "runtimeRequests", "question").await;
        assert_eq!(pending["status"], "pending");
        assert_eq!(world.effects("answer:limited").await.len(), 0);

        let answer = respond("owner", "question", json!({"decision": "accept"}));
        world.dispatch(&answer).await.unwrap();
        let resolved = stored(&world, "runtimeRequests", "question").await;
        assert_eq!(resolved["status"], "resolved");
    }
}

#[tokio::test]
async fn a_limited_caller_answers_a_turn_that_started_within_its_limit() {
    let supervised = json!({"runtimeMode": "approval-required", "interactionMode": "default"});
    let world = asked_by_a_turn(supervised.clone()).await;
    let answer = respond("limited", "question", json!({"decision": "accept"}));
    world.dispatch_limited(&supervised, &answer).await.unwrap();
    let resolved = stored(&world, "runtimeRequests", "question").await;
    assert_eq!(resolved["status"], "resolved");
    let delivered = requests(&world, "answer:limited").await;
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0]["decision"], "accept");
}

#[tokio::test]
async fn an_answer_to_a_request_that_is_over_or_elsewhere_changes_nothing() {
    let world = idle().await;
    attach(&world).await;
    for status in ["resolved", "expired", "cancelled"] {
        let fields = json!({"status": status, "responseCapability": live()});
        request(&world, status, fields).await;
        let answer = respond(status, status, json!({"decision": "accept"}));
        assert_eq!(
            refusal(&world, &answer).await,
            format!("Runtime request {status} is {status}.")
        );
    }
    let reason = "The provider session ended.";
    let ended = json!({"type": "not_resumable", "reason": reason});
    request(&world, "ended", json!({"responseCapability": ended})).await;
    let answer = respond("ended", "ended", json!({"decision": "accept"}));
    assert_eq!(refusal(&world, &answer).await, reason);

    let lost = json!({"type": "live", "providerSessionId": "lost"});
    request(&world, "lost", json!({"responseCapability": lost})).await;
    let answer = respond("lost", "lost", json!({"decision": "accept"}));
    assert_eq!(
        refusal(&world, &answer).await,
        "Provider session lost was not found."
    );

    world.dispatch(&create("b", json!({}))).await.unwrap();
    request(&world, "mine", json!({"responseCapability": live()})).await;
    let elsewhere = json!({"threadId": "b", "decision": "accept"});
    assert_eq!(
        refusal(&world, &respond("elsewhere", "mine", elsewhere)).await,
        "Runtime request mine was not found."
    );
    let mine = stored(&world, "runtimeRequests", "mine").await;
    assert_eq!(mine["status"], "pending");
}

/// A refusal never ends as an answer: the provider hears it, and nothing is sent in its place.
#[tokio::test]
async fn a_declined_request_ends_as_cancelled() {
    for decision in ["decline", "cancel"] {
        let world = idle().await;
        attach(&world).await;
        ask(&world, "live", Value::Null, live()).await;
        let approval = json!({"kind": "command", "responseCapability": live()});
        request(&world, "live", approval).await;
        ask(&world, "question", Value::Null, json!({"type": "message"})).await;
        for id in ["live", "question"] {
            let command = respond(id, id, json!({"decision": decision}));
            world.dispatch(&command).await.unwrap();
            let request = stored(&world, "runtimeRequests", id).await;
            assert_eq!(request["decision"], decision);
            let node = stored(&world, "nodes", &format!("node:{id}")).await;
            assert_eq!(node["status"], "cancelled");
            let item = stored(&world, "turnItems", &format!("item:{id}")).await;
            assert_eq!(item["status"], "cancelled");
        }
        let delivered = requests(&world, "answer:live").await;
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0]["decision"], decision);
        assert_eq!(world.effects("answer:question").await.len(), 0);
        assert_eq!(world.projection("a").await["messages"], json!([]));
    }
}

#[tokio::test]
async fn one_of_two_answers_at_once_is_delivered() {
    let world = idle().await;
    attach(&world).await;
    let fields = json!({"kind": "command", "responseCapability": live()});
    request(&world, "approval", fields).await;
    let answers = [
        respond("yes", "approval", json!({"decision": "accept"})),
        respond("no", "approval", json!({"decision": "decline"})),
    ];
    let results = world.race(&answers).await;
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    let mut delivered = requests(&world, "answer:yes").await;
    delivered.extend(requests(&world, "answer:no").await);
    assert_eq!(delivered.len(), 1);
    let approval = stored(&world, "runtimeRequests", "approval").await;
    assert_eq!(delivered[0]["decision"], approval["decision"]);
}

#[tokio::test]
async fn an_answer_goes_into_the_running_turn_only_when_its_provider_takes_input() {
    let world = idle().await;
    let mode = async |world: &World| {
        let command = respond("mode", "question", json!({}));
        let orchestrator = &world.orchestrator.orchestrator;
        orchestrator.answer_dispatch_mode(&command).await.unwrap()
    };
    let behind = json!({"type": "queue_after_active"});
    assert_eq!(mode(&world).await, behind);
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    assert_eq!(mode(&world).await, behind);
    let session_id = world.attached("a", 1, json!({})).await;
    assert_eq!(mode(&world).await, behind);
    let run = world.running("a", 1).await;
    assert_eq!(
        mode(&world).await,
        json!({"type": "steer_active", "targetRunId": run["id"]})
    );
    let without_steering = json!({
        "instanceId": "codex",
        "turns": {"supportsActiveSteering": false},
    });
    world.sessions.set(&session_id, &without_steering);
    assert_eq!(mode(&world).await, behind);
    world.sessions.set(&session_id, &Value::Null);
    assert_eq!(mode(&world).await, behind);
}

#[tokio::test]
async fn a_question_stays_open_when_its_provider_is_disabled_or_the_settings_cannot_be_read() {
    let world = idle().await;
    ask(&world, "question", Value::Null, json!({"type": "message"})).await;
    let answers = json!({"answers": {"color": "Blue", "sizes": []}});
    world.settings.unreadable.store(true, Ordering::SeqCst);
    let unread = respond("unread", "question", answers.clone());
    let sequence = world.sequence("a").await;
    world.refused(&unread).await;
    assert_eq!(world.sequence("a").await, sequence);
    world.settings.unreadable.store(false, Ordering::SeqCst);

    let instance = |enabled: bool| json!({"codex": {"driver": "codex", "enabled": enabled}});
    let set_enabled = |enabled: bool| {
        let mut values = world.settings.values.lock().unwrap();
        values.insert("providerInstances".to_owned(), instance(enabled));
    };
    set_enabled(false);
    assert_eq!(
        refusal(&world, &respond("disabled", "question", answers)).await,
        "The provider for this project is disabled."
    );
    set_enabled(true);
    // Nothing was decided about the first command, so it can be sent again.
    world.dispatch(&unread).await.unwrap();
    let question = stored(&world, "runtimeRequests", "question").await;
    assert_eq!(question["status"], "resolved");
}

#[tokio::test]
async fn an_answer_without_a_reply_or_without_its_question_is_refused() {
    let world = idle().await;
    let capability = json!({"type": "message"});
    request(&world, "bare", json!({"responseCapability": capability})).await;
    let answers = json!({"answers": {"color": "Blue"}});
    assert_eq!(
        refusal(&world, &respond("bare", "bare", answers)).await,
        "The question for this request was not found."
    );

    ask(&world, "optional", Value::Null, capability).await;
    let item = stored(&world, "turnItems", "item:optional").await;
    let optional = json!([{
        "id": "note", "header": "Note", "question": "More?", "options": [], "required": false,
    }]);
    let event = json!({
        "type": "turn-item.updated",
        "threadId": "a",
        "nodeId": "node:optional",
        "payload": spread(&item, json!({"questions": optional})),
    });
    world.write(vec![event]).await;
    let skipped = respond("skipped", "optional", json!({"answers": {"note": ""}}));
    assert_eq!(
        refusal(&world, &skipped).await,
        "Enter an answer before sending."
    );
    assert_eq!(world.thread("a").await["modelSelection"], codex());
}
