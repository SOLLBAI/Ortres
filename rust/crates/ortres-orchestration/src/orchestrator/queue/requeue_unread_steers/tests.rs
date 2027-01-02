#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::helpers::{list, spread, text};
use crate::orchestrator::world::{World, claude, codex, create, message};

/// Thread `a` with a run of `message:active` that its provider works on.
async fn working() -> World {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let active = message("a", "active", json!({}));
    world.dispatch(&active).await.unwrap();
    world.attached("a", 1, json!({})).await;
    world.running("a", 1).await;
    world
}

/// Stores a steer of the active run that its provider has not read. Answers its turn item.
async fn steers(world: &World, id: &str, place: i64, sent: Value, intent: &str) -> Value {
    let run = world.run("a", 1).await;
    let now = world.iso();
    let mut payload = json!({
        "id": format!("message:{id}"),
        "threadId": "a",
        "runId": run["id"],
        "nodeId": run["rootNodeId"],
        "role": "user",
        "text": format!("Text of {id}"),
        "attachments": [],
        "streaming": false,
        "createdBy": "user",
        "creationSource": "web",
        "createdAt": now,
        "updatedAt": now,
    });
    for (field, value) in sent.as_object().unwrap() {
        payload[field] = value.clone();
    }
    let stored = json!({
        "type": "message.updated",
        "threadId": "a",
        "runId": run["id"],
        "payload": payload,
    });
    world.write(vec![stored]).await;
    let item = json!({
        "id": format!("steer:{id}"),
        "ordinal": 1_000_010 + place,
        "status": "pending",
        "completedAt": null,
        "messageId": format!("message:{id}"),
        "text": format!("Text of {id}"),
        "attachments": [],
        "inputIntent": intent,
        "createdBy": "user",
        "creationSource": "web",
    });
    world.item("a", 1, "user_message", item).await
}

/// What the first steer effect of `message:<id>` recorded.
async fn recorded(world: &World, id: &str, fields: Value) {
    let mut request = json!({
        "type": "provider-turn.steer",
        "providerSessionId": "session",
        "providerThreadId": "thread",
        "providerTurnId": "turn",
        "messageId": format!("message:{id}"),
    });
    for (field, value) in fields.as_object().unwrap() {
        request[field] = value.clone();
    }
    world.effect("a", &format!("steer:{id}"), request).await;
}

/// The commands that send the unread steers again once the active run is as `run`.
async fn requeued(world: &World, unread: &[Value], run: Value) -> Vec<Value> {
    let orchestrator = &world.orchestrator.orchestrator;
    let projection = orchestrator.read_command_projection("a", None).await;
    let mut projection = projection.unwrap();
    projection.runs[0] = spread(&projection.runs[0], run);
    let placed = orchestrator.place_steers("a", &projection, unread).await;
    world.settled().await;
    let placed = placed.unwrap().into_iter();
    placed.map(|steer| steer.requeue("a")).collect()
}

fn ended() -> Value {
    json!({"status": "completed", "checkpointId": "checkpoint:a:1"})
}

fn places(commands: &[Value]) -> Vec<(&str, i64)> {
    let place = |command: &Value| command["steerFollowUpAfterRunOrdinal"].as_i64().unwrap();
    commands
        .iter()
        .map(|command| (text(command, "messageId").unwrap(), place(command)))
        .collect()
}

/// A steer runs between the messages sent before and after it.
#[tokio::test]
async fn requeues_unread_steers_behind_the_runs_that_were_queued_before_them() {
    let world = working().await;
    let last = steers(&world, "last", 1, json!({}), "steer").await;
    let second = steers(&world, "second", 3, json!({}), "steer").await;
    let first = steers(&world, "first", 2, json!({}), "steer").await;
    for (id, after) in [("last", 3), ("second", 1), ("first", 1)] {
        recorded(&world, id, json!({"steerFollowUpAfterRunOrdinal": after})).await;
    }
    let commands = requeued(&world, &[last, second, first], ended()).await;
    assert_eq!(
        places(&commands),
        [
            ("message:first", 1),
            ("message:second", 1),
            ("message:last", 3)
        ]
    );
}

#[tokio::test]
async fn a_promoted_message_keeps_the_place_it_had_in_the_queue() {
    let world = working().await;
    let held = json!({"queueHeld": true});
    world.queued("a", "before", json!({}), held.clone()).await;
    let own = world.queued("a", "promoted", json!({}), held.clone()).await;
    world.queued("a", "after", json!({}), held).await;
    world.set_run(&own, json!({"status": "cancelled"})).await;
    let promoted = steers(&world, "promoted", 1, json!({}), "promoted_queued_to_steer").await;
    // Nothing recorded this one's place, so it runs after everything that waits.
    let steer = steers(&world, "steer", 2, json!({}), "steer").await;
    recorded(
        &world,
        "promoted",
        json!({"steerFollowUpAfterRunOrdinal": 4}),
    )
    .await;
    let commands = requeued(&world, &[steer, promoted], ended()).await;
    assert_eq!(
        places(&commands),
        [("message:promoted", 2), ("message:steer", 4)]
    );
}

#[tokio::test]
async fn sends_a_steer_again_as_it_was_sent() {
    let world = working().await;
    let notification = json!({
        "source": {"kind": "background_task"},
        "outcome": "updated",
        "summary": "Done",
    });
    let sent = json!({
        "createdBy": "agent",
        "creationSource": "mcp",
        "senderThreadId": "sender",
        "scheduledTaskId": "task",
        "notification": notification,
    });
    let own_model = steers(&world, "own-model", 1, sent, "steer").await;
    recorded(&world, "own-model", json!({"modelSelection": claude()})).await;
    let runs_model = steers(&world, "runs-model", 2, json!({}), "steer").await;
    let follows = json!({"followsThreadSelection": true});
    let threads_model = steers(&world, "threads-model", 3, follows, "steer").await;
    let commands = requeued(&world, &[own_model, runs_model, threads_model], ended()).await;
    let run_id = world.run("a", 1).await["id"].as_str().unwrap().to_owned();
    assert_eq!(
        commands[0],
        json!({
            "type": "message.dispatch",
            "commandId": format!("command:unread-steer:{run_id}:message:own-model"),
            "threadId": "a",
            "messageId": "message:own-model",
            "steerFollowUpOfRunId": run_id,
            "steerFollowUpAfterRunOrdinal": 1,
            "text": "Text of own-model",
            "attachments": [],
            "modelSelection": claude(),
            "dispatchMode": {"type": "queue_after_active"},
            "createdBy": "agent",
            "creationSource": "mcp",
            "senderThreadId": "sender",
            "scheduledTaskId": "task",
            "notification": notification,
        })
    );
    assert_eq!(commands[1]["modelSelection"], codex());
    // The thread's model counts when it starts, also one that the user picks until then.
    assert_eq!(commands[2].get("modelSelection"), None);
}

#[tokio::test]
async fn leaves_a_steer_alone_while_its_run_can_still_read_it() {
    let world = working().await;
    let steer = steers(&world, "steer", 1, json!({}), "steer").await;
    let unread = [steer];
    assert!(requeued(&world, &unread, json!({})).await.is_empty());
    let active = world.run("a", 1).await;
    let capture = world.capture_pending(&active).await;
    let captures = json!({"status": "completed"});
    let waits = requeued(&world, &unread, captures.clone()).await;
    assert!(waits.is_empty());
    world.capture_settled(&capture).await;
    assert_eq!(requeued(&world, &unread, captures).await.len(), 1);
}

#[tokio::test]
async fn a_stop_tells_the_sending_agent_its_unread_steer_was_dropped() {
    let world = working().await;
    world.dispatch(&create("sender", json!({}))).await.unwrap();
    let active = world.run("a", 1).await;
    let sent = json!({
        "createdBy": "agent",
        "creationSource": "mcp",
        "senderThreadId": "sender",
    });
    let steer = steers(&world, "steer", 1, sent, "steer").await;
    world.stop_requested("a", &active).await;
    world.end("a", "active", "interrupted").await;

    let dropped = world.row("a", "turnItems", &steer["id"]).await;
    assert_eq!(dropped["status"], "cancelled");
    let projection = world.projection("sender").await;
    let messages = list(&projection, "messages");
    let notices: Vec<&Value> = messages
        .iter()
        .filter(|message| message["notification"]["summary"] == "Steer delivery not confirmed")
        .collect();
    assert_eq!(notices.len(), 1, "{messages:?}");
    let notice = notices[0];
    assert_eq!(notice["createdBy"], "agent");
    assert_eq!(notice["creationSource"], "server");
    assert!(
        text(notice, "text")
            .unwrap()
            .contains("Your steer to thread a may not have been delivered")
    );
    assert!(text(notice, "text").unwrap().contains("Text of steer"));
}

/// It would otherwise run although the user stopped the thread.
#[tokio::test]
async fn a_stop_drops_an_unread_steer_and_says_so() {
    let world = working().await;
    let active = world.run("a", 1).await;
    let steer = steers(&world, "steer", 1, json!({}), "steer").await;
    let send = steers(&world, "send", 2, json!({}), "turn_start").await;
    world.stop_requested("a", &active).await;
    world.end("a", "active", "interrupted").await;
    let dropped = world.row("a", "turnItems", &steer["id"]).await;
    assert_eq!(dropped["status"], "cancelled");
    assert_eq!(dropped["completedAt"], dropped["updatedAt"]);
    let projection = world.projection("a").await;
    let mut items = list(&projection, "turnItems").iter();
    let notice = items.find(|item| item["type"] == "system_notice").unwrap();
    assert_eq!(notice["title"], "Steer delivery not confirmed");
    assert_eq!(
        notice["message"],
        "The agent did not confirm reading your steer before Stop. It may not have been delivered. Resend it if needed: \"Text of steer\""
    );
    assert!(notice["ordinal"].as_i64() > dropped["ordinal"].as_i64());
    // Only a steer can end unread; another pending prompt belongs to its own run.
    let send = world.row("a", "turnItems", &send["id"]).await;
    assert_eq!(send["status"], "pending");
}
