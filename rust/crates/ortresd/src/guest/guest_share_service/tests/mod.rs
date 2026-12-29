//! The cases of `GuestShareService.test.ts`, on the real orchestrator, store and command output
//! hub. The clock moves only when a test says so.

mod files;
mod images;
mod items;
mod links;
pub(crate) mod world;

use std::time::Duration;

use futures::{Stream, StreamExt};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::stream::GuestStream;
use super::submit::GuestSubmitRequest;
use super::*;
use crate::guest_attachments::GuestUpload;
use world::{HOST, Joined, PNG, THREAD, World};

const DAY: i64 = 24 * 60 * 60 * 1000;

/// Everything a stream still gives. It must end without the clock.
async fn collect<T>(stream: impl Stream<Item = T>) -> Vec<T> {
    let collected = tokio::time::timeout(Duration::from_secs(20), stream.collect());
    collected.await.expect("the stream ends")
}

/// The first two events, which open every stream.
async fn opening(events: &mut GuestStream) -> [Value; 2] {
    let view = events.next().await.unwrap();
    let snapshot = events.next().await.unwrap();
    assert_eq!(
        kinds(&[view.clone(), snapshot.clone()]),
        ["view", "snapshot"]
    );
    [view, snapshot]
}

/// `view` and `ended`, and the kind of the items of `thread`.
fn kinds(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(|event| match event["type"].as_str().unwrap() {
            "thread" => event["item"]["kind"].as_str().unwrap(),
            other => other,
        })
        .collect()
}

/// The turn items that live events carry.
fn live_items(events: &[Value]) -> Vec<&Value> {
    let live = events.iter().map(|event| &event["item"]["event"]);
    live.filter(|event| event["type"] == "turn-item.updated")
        .map(|event| &event["payload"])
        .collect()
}

fn hello(share_id: &str) -> GuestSubmitRequest {
    says(share_id, "Hello")
}

fn says(share_id: &str, text: &str) -> GuestSubmitRequest {
    GuestSubmitRequest {
        share_id: share_id.to_owned(),
        text: text.to_owned(),
    }
}

fn refusal<T>(result: Result<T, GuestShareAccessError>) -> &'static str {
    result.err().expect("the guest is refused").reason()
}
