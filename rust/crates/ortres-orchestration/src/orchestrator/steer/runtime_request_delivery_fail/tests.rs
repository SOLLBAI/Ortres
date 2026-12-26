#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::super::runtime_request_respond::tests::{ask, attach, idle, live, stored};
use crate::orchestrator::prelude::*;
use crate::orchestrator::world::on;

fn errors(projection: &Value) -> Vec<&Value> {
    let items = list(projection, "turnItems").iter();
    items.filter(|item| item["type"] == "error").collect()
}

#[tokio::test]
async fn reports_an_answer_that_never_reaches_its_provider_without_reopening_it() {
    let world = idle().await;
    attach(&world).await;
    ask(&world, "question", Value::Null, live()).await;
    let answers = json!({"color": "Blue"});
    let fields = json!({"requestId": "question", "answers": answers});
    let answer = on("a", "runtime-request.respond", fields);
    world.dispatch(&answer).await.unwrap();
    assert_eq!(errors(&world.projection("a").await).len(), 0);

    let fail = |command_id: &str| {
        let fields = json!({"commandId": command_id, "requestId": "question"});
        on("a", "runtime-request.delivery.fail", fields)
    };
    world.dispatch(&fail("fail")).await.unwrap();
    // The worker may report the same delivery again after a crash.
    world.dispatch(&fail("fail:again")).await.unwrap();
    let failed = world.projection("a").await;
    let reported = errors(&failed);
    assert_eq!(reported.len(), 1);
    assert_eq!(reported[0]["status"], "failed");
    assert_eq!(reported[0]["nodeId"], "node:question");
    assert_eq!(
        reported[0]["failure"]["message"],
        RUNTIME_REQUEST_DELIVERY_FAILED_MESSAGE
    );
    let request = stored(&world, "runtimeRequests", "question").await;
    assert_eq!(request["status"], "resolved");
    assert_eq!(request["answers"], answers);
}

#[tokio::test]
async fn a_failed_delivery_to_a_deleted_thread_or_without_a_node_shows_nothing() {
    let world = idle().await;
    attach(&world).await;
    let fail = |command_id: &str| {
        let fields = json!({"commandId": command_id, "requestId": "question"});
        on("a", "runtime-request.delivery.fail", fields)
    };
    world.refused(&fail("missing")).await;
    ask(&world, "question", Value::Null, live()).await;
    let deleted = spread(&world.thread("a").await, json!({"deletedAt": world.iso()}));
    let event = json!({"type": "thread.deleted", "threadId": "a", "payload": deleted});
    world.write(vec![event]).await;
    world.refused(&fail("deleted")).await;
    assert_eq!(errors(&world.projection("a").await).len(), 0);
}
