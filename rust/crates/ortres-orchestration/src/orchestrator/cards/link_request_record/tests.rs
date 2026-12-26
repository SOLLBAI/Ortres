#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::OrchestratorError;
use crate::orchestrator::helpers::spread;
use crate::orchestrator::world::{World, create, message, on};

/// Thread `a` whose turn runs, and the run.
async fn world_with_run() -> (World, Value) {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    world.attached("a", 1, json!({})).await;
    let run = world.running("a", 1).await;
    (world, run)
}

/// `link_request.record` of `card:<card>` as `run` asks for it.
fn record(run: &Value, card: &str, status: &str, fields: Value) -> Value {
    let command = on(
        "a",
        "link_request.record",
        json!({
            "commandId": format!("record:{card}:{status}"),
            "runId": run["id"],
            "nodeId": run["rootNodeId"],
            "turnItemId": format!("card:{card}"),
            "reason": "Needed for the work",
            "linkStatus": status,
        }),
    );
    spread(&command, fields)
}

async fn card(world: &World, card: &str) -> Value {
    let id = json!(format!("card:{card}"));
    world.row("a", "turnItems", &id).await
}

async fn cause(world: &World, command: &Value) -> String {
    match world.refused(command).await {
        OrchestratorError::Dispatch {
            cause: Some(cause), ..
        } => cause.to_string(),
        error => panic!("{error}"),
    }
}

fn wake() -> Value {
    json!({
        "messageId": "message:linked",
        "text": "Linked.",
        "notification": {
            "source": {"kind": "system"},
            "outcome": "completed",
            "summary": "Box is linked",
        },
    })
}

/// The cards half of "records a secret and a link card without reading the thread's history". What
/// the reads cost is a test of `get_run_card_records`.
#[tokio::test]
async fn records_a_secret_and_a_link_card_in_the_turn_that_asked() {
    let (world, run) = world_with_run().await;
    let secret = on(
        "a",
        "secret_request.record",
        json!({
            "runId": run["id"],
            "nodeId": run["rootNodeId"],
            "turnItemId": "card:secret",
            "reason": "Needed for the work",
            "label": "Token",
            "secretStatus": "pending",
        }),
    );
    world.dispatch(&secret).await.unwrap();
    let link = record(
        &run,
        "link",
        "pending",
        json!({"url": "https://example.test"}),
    );
    world.dispatch(&link).await.unwrap();
    for (id, item_type) in [("secret", "secret_request"), ("link", "link_request")] {
        let item = card(&world, id).await;
        assert_eq!(item["type"], item_type);
        assert_eq!(item["providerTurnId"], "turn:a:1");
    }
    assert_eq!(card(&world, "link").await["title"], "https://example.test");
}

#[tokio::test]
async fn a_link_closes_the_older_cards_that_asked_for_the_same_machine() {
    let (world, run) = world_with_run().await;
    let url = json!({"url": "https://box.test"});
    for (id, fields) in [
        ("same", url.clone()),
        ("answering", url.clone()),
        (
            "more-access",
            json!({"url": "https://box.test", "requestedAccess": "read-only"}),
        ),
        ("elsewhere", json!({"url": "https://other.test"})),
        ("linked", url.clone()),
        ("newer", url),
    ] {
        world
            .dispatch(&record(&run, id, "pending", fields))
            .await
            .unwrap();
    }
    let answer = json!({
        "url": "https://box.test",
        "linkedEnvironmentId": "environment:box",
        "answeringTurnItemIds": ["card:answering", "card:linked"],
    });
    let linked = record(&run, "linked", "linked", answer);
    world.dispatch(&linked).await.unwrap();
    for (id, status) in [
        ("same", "cancelled"),
        ("answering", "pending"),
        ("more-access", "pending"),
        ("elsewhere", "pending"),
        ("linked", "linked"),
        ("newer", "pending"),
    ] {
        assert_eq!(card(&world, id).await["linkStatus"], status, "{id}");
    }
    let same = card(&world, "same").await;
    assert_eq!(same["status"], "cancelled");
    assert_eq!(same["completedAt"], world.iso());
    let linked = card(&world, "linked").await;
    assert_eq!(linked["linkedEnvironmentId"], "environment:box");
    for field in ["answeringTurnItemIds", "wake", "commandId", "turnItemId"] {
        assert_eq!(linked.get(field), None, "{field}");
    }
}

/// The user answers when they come back, which can be long after the turn that asked.
#[tokio::test]
async fn an_answer_lands_after_its_run_ended_and_wakes_the_agent_once() {
    let (world, run) = world_with_run().await;
    let asked = record(&run, "link", "pending", json!({"label": "Box"}));
    world.dispatch(&asked).await.unwrap();
    world.ended("a", 1, "completed").await;
    let late = record(&run, "late", "pending", json!({}));
    let not_active = format!("Run {} is not active.", run["id"].as_str().unwrap());
    assert_eq!(cause(&world, &late).await, not_active);

    let fields = json!({"label": "Box", "wake": wake()});
    let linked = record(&run, "link", "linked", fields.clone());
    world.dispatch(&linked).await.unwrap();
    let woken = world.run_of("a", "linked").await;
    assert_eq!(woken["ordinal"], 2);
    let told = world.row("a", "messages", &json!("message:linked")).await;
    assert_eq!(told["text"], "Linked.");
    assert_eq!(told["createdBy"], "agent");
    assert_eq!(told["notification"]["summary"], "Box is linked");

    // A second answer to the closed card changes nothing and wakes nobody.
    let again = spread(
        &record(&run, "link", "failed", fields),
        json!({"wake": spread(&wake(), json!({"messageId": "message:again"}))}),
    );
    let repeated = world.dispatch(&again).await.unwrap();
    assert_eq!(World::event_types(&repeated), ["turn-item.updated"]);
    assert_eq!(card(&world, "link").await["linkStatus"], "linked");
    assert_eq!(world.queue_of("a").await.len(), 2);
}

#[tokio::test]
async fn an_answer_does_not_wake_an_archived_thread() {
    let (world, run) = world_with_run().await;
    let asked = record(&run, "link", "pending", json!({}));
    world.dispatch(&asked).await.unwrap();
    assert_eq!(card(&world, "link").await["title"], "Link an environment");
    world.ended("a", 1, "completed").await;
    let archived_at = world.iso();
    world
        .set_thread("a", json!({"archivedAt": archived_at}))
        .await;
    let failed = record(&run, "link", "failed", json!({"wake": wake()}));
    let answered = world.dispatch(&failed).await.unwrap();
    assert_eq!(World::event_types(&answered), ["turn-item.updated"]);
    let item = card(&world, "link").await;
    assert_eq!(item["status"], "failed");
    assert_eq!(world.queue_of("a").await, ["1 completed"]);
}

/// A tool call that was on its way when the user stopped the turn.
#[tokio::test]
async fn a_stopped_run_opens_no_new_card() {
    let (world, run) = world_with_run().await;
    let asked = record(&run, "link", "pending", json!({}));
    world.dispatch(&asked).await.unwrap();
    world.stop_requested("a", &run).await;
    let not_active = format!("Run {} is not active.", run["id"].as_str().unwrap());
    let another = record(&run, "another", "pending", json!({}));
    assert_eq!(cause(&world, &another).await, not_active);
    // The card it left can still be answered.
    let cancelled = record(&run, "link", "cancelled", json!({}));
    world.dispatch(&cancelled).await.unwrap();
    assert_eq!(card(&world, "link").await["status"], "cancelled");
}

#[tokio::test]
async fn an_answer_keeps_the_root_that_asked_and_a_new_card_needs_the_current_one() {
    let (world, run) = world_with_run().await;
    let asked = record(&run, "link", "pending", json!({}));
    world.dispatch(&asked).await.unwrap();
    let steered = json!({"rootNodeId": "node:steered", "activeAttemptId": "attempt:steered"});
    world.set_run(&run, steered).await;
    let stale = record(&run, "stale", "pending", json!({}));
    let expected = format!(
        "Node {} is not the root of run {}.",
        run["rootNodeId"].as_str().unwrap(),
        run["id"].as_str().unwrap()
    );
    assert_eq!(cause(&world, &stale).await, expected);
    let linked = json!({"nodeId": "node:steered"});
    let linked = record(&run, "link", "linked", linked);
    world.dispatch(&linked).await.unwrap();
    let item = card(&world, "link").await;
    assert_eq!(item["nodeId"], run["rootNodeId"]);
    assert_eq!(item["providerTurnId"], "turn:a:1");
    assert_eq!(item["linkStatus"], "linked");
}
