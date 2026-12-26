#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::OrchestratorError;
use crate::orchestrator::helpers::spread;
use crate::orchestrator::world::{World, claude, create, message};

/// Thread `a` whose turn runs, and thread `b` that it created.
async fn created() -> (World, Value) {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    let run = world.running("a", 1).await;
    let target = create("b", json!({"modelSelection": claude()}));
    world.dispatch(&target).await.unwrap();
    let command = json!({
        "type": "thread.created.record",
        "commandId": "record:b",
        "parentThreadId": "a",
        "parentRunId": run["id"],
        "parentNodeId": run["rootNodeId"],
        "targetThreadId": "b",
        "targetRunId": null,
    });
    (world, command)
}

#[tokio::test]
async fn shows_the_thread_that_a_turn_created_in_that_turn() {
    let (world, command) = created().await;
    world.dispatch(&command).await.unwrap();
    let card = json!("turn-item:created-thread:record%3Ab");
    let item = world.row("a", "turnItems", &card).await;
    assert_eq!(item["type"], "thread_created");
    assert_eq!(item["title"], "Thread b");
    assert_eq!(item["targetThreadId"], "b");
    assert_eq!(item["targetProviderInstanceId"], "claude");
    assert_eq!(item["targetModel"], "claude-sonnet-5");
    assert_eq!(item["providerTurnId"], "turn:a:1");
    assert_eq!(item["runId"], command["parentRunId"]);
    // The retry of a tool call finds its receipt and adds nothing.
    let sequence = world.sequence("a").await;
    world.dispatch(&command).await.unwrap();
    assert_eq!(world.sequence("a").await, sequence);
}

#[tokio::test]
async fn refuses_a_card_that_belongs_to_no_turn_or_names_a_strangers_run() {
    let (world, command) = created().await;
    let run_of_a = &command["parentRunId"];
    world.project("q").await;
    let elsewhere = create("elsewhere", json!({"projectId": "q"}));
    world.dispatch(&elsewhere).await.unwrap();
    let refusals = [
        (
            json!({"parentNodeId": "none"}),
            format!(
                "Parent node none is not the root of run {}.",
                run_of_a.as_str().unwrap()
            ),
        ),
        (
            json!({"targetThreadId": "elsewhere"}),
            "Target thread elsewhere belongs to another project.".to_owned(),
        ),
        (
            json!({"targetRunId": run_of_a}),
            format!(
                "Target run {} does not belong to thread b.",
                run_of_a.as_str().unwrap()
            ),
        ),
    ];
    let sequence = world.sequence("a").await;
    for (index, (fields, expected)) in refusals.into_iter().enumerate() {
        let command = spread(
            &spread(&command, fields),
            json!({"commandId": format!("refused:{index}")}),
        );
        let OrchestratorError::Dispatch { cause, .. } = world.refused(&command).await else {
            panic!("{expected}");
        };
        assert_eq!(cause.unwrap().to_string(), expected);
    }
    assert_eq!(world.sequence("a").await, sequence);
}
