#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::helpers::{list, spread};
use crate::orchestrator::world::{World, create, on};

async fn shared_thread() -> World {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let fields = json!({
        "shareId": "share:one",
        "host": "env.t3.test",
        "expiresAt": "2099-01-01T00:00:00.000Z",
    });
    let open = on("a", "thread.guest-share.open", fields);
    world.dispatch(&open).await.unwrap();
    world
}

fn redeem(command_id: &str) -> Value {
    let fields = json!({"commandId": command_id, "shareId": "share:one", "guestName": "Sam"});
    on("a", "thread.guest-share.redeem", fields)
}

fn submit(command_id: &str, text: &str) -> Value {
    let fields = json!({
        "commandId": command_id,
        "shareId": "share:one",
        "guestMessageId": "guest-message:one",
        "text": text,
    });
    on("a", "thread.guest-message.submit", fields)
}

fn owner_message(id: &str, fields: Value) -> Value {
    let command = json!({
        "type": "message.dispatch",
        "commandId": id,
        "threadId": "a",
        "messageId": id,
        "text": "ignored: the server sends the guest's own text",
        "attachments": [],
        "dispatchMode": {"type": "defer_start"},
        "createdBy": "user",
        "creationSource": "web",
    });
    spread(&command, fields)
}

fn send_guest_message(id: &str) -> Value {
    owner_message(id, json!({"guestMessageId": "guest-message:one"}))
}

/// "redeems a guest link once and sends each guest message once, with its turn".
#[tokio::test]
async fn redeems_once_and_sends_each_guest_message_once() {
    let world = shared_thread().await;
    world.dispatch(&redeem("redeem-1")).await.unwrap();
    world.refused(&redeem("redeem-2")).await;

    let text = "Why not keep the old cache?";
    world.dispatch(&submit("submit-1", text)).await.unwrap();
    let shell = world.shell("a").await.unwrap();
    assert_eq!(shell["pendingGuestMessageCount"], 1);

    let fields = json!({
        "shareId": "share:replacement",
        "host": "env.t3.test",
        "expiresAt": "2099-01-01T00:00:00.000Z",
        "commandId": "replace",
    });
    world
        .refused(&on("a", "thread.guest-share.open", fields))
        .await;
    assert_eq!(world.thread("a").await["guestShare"]["id"], "share:one");

    world.dispatch(&send_guest_message("send-1")).await.unwrap();
    let projection = world.projection("a").await;
    let statuses: Vec<&Value> = list(&projection["thread"]["guestShare"], "messages")
        .iter()
        .map(|message| &message["status"])
        .collect();
    assert_eq!(statuses, ["sent"]);
    let sent = &projection["messages"][0];
    assert_eq!(
        sent["text"],
        format!("Message from guest Sam, sent by the owner:\n\n{text}")
    );
    assert_eq!(
        sent["context"]["guest"],
        json!({
            "guestMessageId": "guest-message:one",
            "name": "Sam",
            "text": text,
            "shareId": "share:one",
        })
    );
    assert_eq!(list(&projection, "runs").len(), 1);
    let shell = world.shell("a").await.unwrap();
    assert_eq!(shell["pendingGuestMessageCount"], 0);

    // A second owner device clicking Send must not start another turn.
    world.refused(&send_guest_message("send-2")).await;
    assert_eq!(list(&world.projection("a").await, "runs").len(), 1);
}

/// "rejects guest messages until the link is redeemed and after archive".
#[tokio::test]
async fn refuses_messages_before_the_link_is_redeemed_and_ends_it_on_archive() {
    let world = shared_thread().await;
    world.refused(&submit("early", "Hello")).await;

    let archive = on("a", "thread.archive", json!({}));
    world.dispatch(&archive).await.unwrap();
    assert!(world.thread("a").await["guestShare"].is_null());
}

/// "drops guest attribution that a client sends on its own message".
#[tokio::test]
async fn drops_attribution_that_a_client_sends_itself() {
    let world = shared_thread().await;
    let guest = json!({"guestMessageId": "guest-message:one", "name": "Sam", "text": "Mine"});
    let context = json!({"context": {"version": 1, "records": [], "guest": guest}});
    let message = owner_message("owner", context);
    world.dispatch(&message).await.unwrap();
    let sent = &world.projection("a").await["messages"][0];
    assert!(sent["context"].get("guest").is_none());
}

/// "brings a settled thread back when its guest sends a request".
#[tokio::test]
async fn a_guest_request_brings_a_settled_thread_back() {
    let world = shared_thread().await;
    world.dispatch(&redeem("redeem")).await.unwrap();
    let settle = on("a", "thread.settle", json!({}));
    world.dispatch(&settle).await.unwrap();
    assert_eq!(world.thread("a").await["settledOverride"], "settled");

    world.dispatch(&submit("submit", "Why?")).await.unwrap();
    let thread = world.thread("a").await;
    assert_eq!(thread["settledOverride"], Value::Null);
    assert_eq!(thread["settledAt"], Value::Null);
}

#[tokio::test]
async fn refuses_to_share_a_deleted_thread() {
    let world = shared_thread().await;
    world
        .dispatch(&on("a", "thread.delete", json!({})))
        .await
        .unwrap();

    let refused = world.refused(&redeem("late")).await;

    assert_eq!(
        refused.cause().map(ToString::to_string),
        Some("Thread a is deleted.".to_owned())
    );
}
