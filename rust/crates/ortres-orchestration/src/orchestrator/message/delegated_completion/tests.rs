#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::orchestrator::message::DispatchMode;
use crate::orchestrator::message::queue_message::tests::{agent, records, refusal};
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::{World, codex, create, message, queue};

const PARENT: &str = "run:thread:a:ordinal:1";

/// `seedParentWithTerminalTask`: thread `a` with a run that `ended` or still runs. It delegated
/// `tasks`, each `(id, deliveryState, result)`, and owes `message:results` about `delivered`.
pub(in crate::orchestrator::message) async fn with_results(
    ended: bool,
    tasks: &[(&str, &str, &str)],
    delivered: &[&str],
) -> World {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    let run = world.run("a", 1).await;
    let now = world.iso();
    let delivery = json!({
        "generation": 1,
        "messageId": "message:results",
        "taskIds": delivered,
    });
    let cohort = json!({
        "disposition": "open",
        "nextGeneration": 2,
        "delivery": if delivered.is_empty() { Value::Null } else { delivery },
    });
    let mut parent = spread(&run, json!({"delegatedCompletion": cohort}));
    if ended {
        parent = spread(&parent, json!({"status": "completed", "completedAt": now}));
    }
    let mut events = vec![json!({
        "type": "run.updated",
        "threadId": "a",
        "runId": run["id"],
        "payload": parent,
    })];
    events.extend(tasks.iter().map(|(id, state, result)| {
        json!({
            "type": "subagent.updated",
            "threadId": "a",
            "runId": run["id"],
            "nodeId": id,
            "payload": {
                "id": id,
                "threadId": "a",
                "runId": run["id"],
                "parentNodeId": run["rootNodeId"],
                "origin": "app_owned",
                "createdBy": "agent",
                "driver": "codex",
                "providerInstanceId": "codex",
                "providerThreadId": null,
                "childThreadId": null,
                "nativeTaskRef": null,
                "prompt": "Inspect the delivered ownership edge.",
                "title": null,
                "model": null,
                "completionWake": "always",
                "completionDelivery": {"state": state, "observedByRunId": null},
                "status": "completed",
                "result": result,
                "startedAt": now,
                "completedAt": now,
                "updatedAt": now,
            },
        })
    }));
    world.write(events).await;
    world
}

/// The message that tells about `task_ids`.
pub(in crate::orchestrator::message) fn results(task_ids: &[&str]) -> Value {
    let completion = json!({"parentRunId": PARENT, "generation": 1, "taskIds": task_ids});
    queue(
        "a",
        "results",
        agent("server", json!({"delegatedCompletion": completion})),
    )
}

async fn told(world: &World) -> Value {
    let projection = world.projection("a").await;
    let message = find(list(&projection, "messages"), Some("message:results"));
    message.unwrap().clone()
}

/// In the TypeScript case the parent reads as running without a turn, as here.
#[tokio::test]
async fn builds_completion_text_and_metadata_from_the_same_live_cohort() {
    let task = ("task:first", "claimed", "child finished");
    let world = with_results(false, &[task], &["task:first", "task:second"]).await;
    world.dispatch(&results(&["task:first"])).await.unwrap();
    let message = told(&world).await;
    assert_eq!(
        message["delegatedCompletion"],
        json!({
            "parentRunId": PARENT,
            "generation": 1,
            "taskIds": ["task:first", "task:second"],
        })
    );
    let told = required(&message, "text");
    for part in ["task:first", "task:second", "task_status", "child finished"] {
        assert!(told.contains(part), "{told}");
    }
}

#[tokio::test]
async fn counts_already_delivered_siblings_in_the_completion_notice() {
    let tasks = [
        ("task:first", "claimed", "child finished"),
        ("task:second", "claimed", "child finished"),
        ("task:earlier", "delivered", "child finished"),
    ];
    let world = with_results(true, &tasks, &["task:first", "task:second"]).await;
    world.dispatch(&results(&["task:first"])).await.unwrap();
    let projection = world.projection("a").await;
    let mut items = list(&projection, "turnItems").iter();
    let notice = items.find(|item| item["type"] == "notification").unwrap();
    let summary = required(notice, "summary");
    assert!(
        summary.starts_with("2 of 3 delegated tasks finished:"),
        "{summary}"
    );
}

/// `{name, first, second, inlineFirst, inlineSecond}` of the TypeScript case.
#[tokio::test]
async fn uses_task_status_beyond_the_inline_budget() {
    for (name, first, second, inline_first, inline_second) in [
        (
            "oversized UTF-8 result",
            "界".repeat(6000),
            "small result".to_owned(),
            false,
            true,
        ),
        (
            "combined results",
            "a".repeat(10_000),
            "b".repeat(10_000),
            true,
            false,
        ),
    ] {
        let tasks = [
            ("task:first", "claimed", first.as_str()),
            ("task:second", "claimed", second.as_str()),
        ];
        let ids = ["task:first", "task:second"];
        let world = with_results(false, &tasks, &ids).await;
        world.dispatch(&results(&ids)).await.unwrap();
        let message = told(&world).await;
        let told = required(&message, "text");
        assert_eq!(told.contains(&first), inline_first, "{name}");
        assert_eq!(told.contains(&second), inline_second, "{name}");
        assert!(told.contains("task_status"), "{name}");
    }
}

#[tokio::test]
async fn refuses_a_delivery_that_is_no_longer_wanted() {
    let task = ("task:first", "claimed", "child finished");
    let world = with_results(true, &[task], &["task:first"]).await;
    let command = results(&["task:first"]);
    let mut sent = 0;
    let mut numbered = |fields: Value| {
        sent += 1;
        let command = spread(&command, json!({"commandId": format!("refused:{sent}")}));
        spread(&command, fields)
    };
    let not_queued = json!({"dispatchMode": {"type": "start_immediately"}});
    for fields in [
        json!({"createdBy": "user"}),
        json!({"creationSource": "mcp"}),
        not_queued,
    ] {
        assert_eq!(
            refusal(&world, &numbered(fields)).await,
            "Delegated completion delivery must be a server-created queued message."
        );
    }
    let gone = "Delegated completion delivery is no longer dispatchable.";
    let older = json!({"parentRunId": PARENT, "generation": 0, "taskIds": ["task:first"]});
    let elsewhere = json!({"parentRunId": "run:gone", "generation": 1, "taskIds": []});
    for fields in [
        json!({"messageId": "message:other"}),
        json!({"delegatedCompletion": older}),
        json!({"delegatedCompletion": elsewhere}),
    ] {
        let refused = numbered(fields);
        assert_eq!(refusal(&world, &refused).await, gone);
    }

    let read = async |change: &dyn Fn(&mut ThreadRecords)| {
        let mut records = records(&world).await;
        change(&mut records);
        let orchestrator = &world.orchestrator.orchestrator;
        let queued = DispatchMode::QueueAfterActive;
        orchestrator
            .message_delegated_completion(&command, &records, &queued)
            .is_ok()
    };
    assert!(read(&|_| {}).await);
    let stopped = |records: &mut ThreadRecords| {
        records.runs[0]["delegatedCompletion"]["disposition"] = json!("stopped");
    };
    assert!(!read(&stopped).await);

    // Once it was delivered, it is not delivered again.
    world.dispatch(&command).await.unwrap();
    let again = spread(&command, json!({"commandId": "again"}));
    assert_eq!(refusal(&world, &again).await, gone);
    assert_eq!(world.thread("a").await["modelSelection"], codex());
}
