//! The user's messages in a team's chat (`replyBatching.ts`). A message waits in the document
//! until the app that runs the team sends it to its agent.

use serde_json::{Value, json};

use super::document::{self as document, list_mut, millis, number, some_text, text};
use super::edits::set_updated;

fn push(doc: &mut Value, conversation: &str, message: Value) {
    if !doc["messages"].is_object() {
        doc["messages"] = json!({});
    }
    if let Some(log) = list_mut(&mut doc["messages"], conversation) {
        log.push(message);
    }
    set_updated(doc);
}

/// `queueBatchedMessage`; without a recipient the message only stays in the chat.
pub fn post(doc: &mut Value, team: &str, to: Option<&str>, id: &str, at: &str, words: &str) {
    let mut message = json!({
        "id": id,
        "role": "user",
        "text": words,
        "at": at,
        "recipientId": to,
    });
    if to.is_some() {
        message["visibility"] = json!("group");
        message["pending"] = json!(true);
    }
    push(doc, team, message);
}

fn is_waiting(message: &Value) -> bool {
    document::flag(message, "pending")
}

/// `unsendWaitingMessage`: one that already went out stays.
pub fn unsend(doc: &mut Value, team: &str, id: &str) {
    if let Some(log) = list_mut(&mut doc["messages"], team) {
        log.retain(|message| text(message, "id") != id || !is_waiting(message));
    }
}

/// `groupBatchDeadline`: when the waiting messages of a team go out.
pub fn deadline(doc: &Value, group: &Value) -> Option<i64> {
    let last = document::messages(doc, text(group, "id"))
        .iter()
        .filter(|message| is_waiting(message) && some_text(message, "recipientId").is_some())
        .filter_map(|message| millis(text(message, "at")))
        .max()?;
    Some(last + (number(group, "replyDelaySeconds").max(0.) * 1000.) as i64)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use core::prelude::v1::test;

    use super::*;
    use crate::screens::agents::recorded;

    #[test]
    fn a_waiting_message_can_be_taken_back() {
        let mut doc = recorded()["workspace"].clone();
        let count = |doc: &Value| document::messages(doc, "team-shop").len();
        let before = count(&doc);
        doc["groups"][0]["replyDelaySeconds"] = json!(60);
        post(
            &mut doc,
            "team-shop",
            Some("mia"),
            "new",
            "2026-12-30T10:00:00.000Z",
            "Hello",
        );
        let group = document::group(&doc, "team-shop").unwrap();
        assert_eq!(deadline(&doc, group), millis("2026-12-30T10:01:00.000Z"));
        unsend(&mut doc, "team-shop", "m1");
        unsend(&mut doc, "team-shop", "new");
        assert_eq!(count(&doc), before);
    }
}
