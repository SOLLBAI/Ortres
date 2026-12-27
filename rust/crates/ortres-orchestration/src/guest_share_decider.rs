#![allow(dead_code)]

//! `apps/server/src/orchestration-v2/GuestShareDecider.ts`: pure decisions over the JSON shape of
//! `OrchestrationV2AppThread` and its guest-share commands.

use std::collections::HashSet;

use serde_json::{Map, Value};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

pub type GuestShareCommand = Value;

/// Failures a guest may be told about. Any other dispatch failure reaches them as "rejected".
pub const GUEST_FAILURE: [(&str, &str); 4] = [
    ("inactive", "This guest link is no longer active."),
    ("used", "This guest link was already used."),
    (
        "busy",
        "Wait for the owner to answer your earlier messages.",
    ),
    (
        "filesBusy",
        "Wait for the owner to answer your earlier messages before you attach more files.",
    ),
];

const GUEST_PENDING_MESSAGE_LIMIT: usize = 3;
const GUEST_RESOLVED_MESSAGE_LIMIT: usize = 20;
const GUEST_PENDING_ATTACHMENT_BYTES_LIMIT: f64 = 20.0 * 1024.0 * 1024.0;

pub fn failure(name: &str) -> &'static str {
    for (entry, message) in GUEST_FAILURE {
        if entry == name {
            return message;
        }
    }
    ""
}

fn field_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn field_string(value: &Value, key: &str) -> String {
    field_str(value, key).unwrap_or("").to_owned()
}

fn guest_share(thread: &Value) -> Option<&Value> {
    match thread.get("guestShare") {
        Some(value) if !value.is_null() => Some(value),
        _ => None,
    }
}

fn share_messages(share: &Value) -> &[Value] {
    match share.get("messages") {
        Some(Value::Array(messages)) => messages.as_slice(),
        _ => &[],
    }
}

fn epoch_millis(text: &str) -> Option<i128> {
    let parsed = OffsetDateTime::parse(text, &Rfc3339).ok()?;
    Some(parsed.unix_timestamp_nanos() / 1_000_000)
}

fn is_expired(share: &Value, now: &str) -> bool {
    let Some(now_millis) = epoch_millis(now) else {
        return false;
    };
    let Some(expires_millis) = field_str(share, "expiresAt").and_then(epoch_millis) else {
        return false;
    };
    now_millis >= expires_millis
}

fn pending_attachments(share: Option<&Value>) -> Vec<Value> {
    let Some(share) = share else {
        return Vec::new();
    };
    let mut attachments = Vec::new();
    for message in share_messages(share) {
        if field_str(message, "status") != Some("pending") {
            continue;
        }
        if let Some(Value::Array(message_attachments)) = message.get("attachments") {
            attachments.extend(message_attachments.iter().cloned());
        }
    }
    attachments
}

/// Stored files a share change leaves behind: those of waiting messages that were dismissed or
/// dropped with the share. A sent message keeps its files, which its thread message now holds.
pub fn released_guest_attachment_ids(before: Option<&Value>, after: Option<&Value>) -> Vec<String> {
    let same_share = match (before, after) {
        (Some(before), Some(after)) => before.get("id") == after.get("id"),
        _ => false,
    };
    let mut kept = HashSet::new();
    if same_share && let Some(after) = after {
        for message in share_messages(after) {
            if field_str(message, "status") == Some("dismissed") {
                continue;
            }
            if let Some(Value::Array(attachments)) = message.get("attachments") {
                for attachment in attachments {
                    if let Some(id) = field_str(attachment, "id") {
                        kept.insert(id.to_owned());
                    }
                }
            }
        }
    }
    pending_attachments(before)
        .iter()
        .filter_map(|attachment| field_str(attachment, "id"))
        .filter(|id| !kept.contains(*id))
        .map(str::to_owned)
        .collect()
}

/// Keeps every pending message and only the newest resolved ones.
fn trim_resolved(messages: &[Value]) -> Vec<Value> {
    let mut resolved_budget = GUEST_RESOLVED_MESSAGE_LIMIT;
    let mut kept = Vec::new();
    for message in messages.iter().rev() {
        if field_str(message, "status") != Some("pending") {
            if resolved_budget == 0 {
                continue;
            }
            resolved_budget -= 1;
        }
        kept.push(message.clone());
    }
    kept.reverse();
    kept
}

fn resolve_message(share: &Value, guest_message_id: &str, status: &str) -> Result<Value, String> {
    let message = share_messages(share)
        .iter()
        .find(|candidate| field_str(candidate, "id") == Some(guest_message_id));
    let Some(message) = message else {
        return Err(format!("Guest message {guest_message_id} is not pending."));
    };
    if field_str(message, "status") != Some("pending") {
        return Err(format!("Guest message {guest_message_id} is not pending."));
    }
    let updated_messages: Vec<Value> = share_messages(share)
        .iter()
        .map(|candidate| {
            if field_str(candidate, "id") == Some(guest_message_id) {
                let mut object = match candidate.as_object() {
                    Some(object) => object.clone(),
                    None => Map::new(),
                };
                object.insert("status".to_owned(), Value::String(status.to_owned()));
                Value::Object(object)
            } else {
                candidate.clone()
            }
        })
        .collect();
    let trimmed = trim_resolved(&updated_messages);
    let mut next = match share.as_object() {
        Some(object) => object.clone(),
        None => Map::new(),
    };
    next.insert("messages".to_owned(), Value::Array(trimmed));
    Ok(Value::Object(next))
}

fn with_share(thread: &Value, guest_share: Value, now: &str) -> Result<Value, String> {
    let mut object = match thread.as_object() {
        Some(object) => object.clone(),
        None => return Err(String::new()),
    };
    object.insert("guestShare".to_owned(), guest_share);
    object.insert("updatedAt".to_owned(), Value::String(now.to_owned()));
    Ok(Value::Object(object))
}

/// Applies a guest share command to the thread. The orchestrator runs commands one at a time, so
/// checking state here is what makes a link redeem once and a message send once.
pub fn decide_guest_share_command(
    thread: &Value,
    command: &GuestShareCommand,
    now: &str,
) -> Result<Value, String> {
    let share = guest_share(thread);
    let command_type = field_str(command, "type").unwrap_or("");
    match command_type {
        "thread.guest-share.open" => {
            if thread.get("archivedAt") != Some(&Value::Null) {
                return Err("Archived threads cannot be shared.".to_owned());
            }
            if let Some(share) = share
                && share_messages(share)
                    .iter()
                    .any(|message| field_str(message, "status") == Some("pending"))
            {
                return Err(
                    "Answer or dismiss waiting guest messages before replacing this link."
                        .to_owned(),
                );
            }
            let mut opened = Map::new();
            opened.insert(
                "id".to_owned(),
                Value::String(field_string(command, "shareId")),
            );
            opened.insert(
                "host".to_owned(),
                Value::String(field_string(command, "host")),
            );
            opened.insert("createdAt".to_owned(), Value::String(now.to_owned()));
            opened.insert(
                "expiresAt".to_owned(),
                command.get("expiresAt").cloned().unwrap_or(Value::Null),
            );
            opened.insert("guestName".to_owned(), Value::Null);
            opened.insert("messages".to_owned(), Value::Array(Vec::new()));
            with_share(thread, Value::Object(opened), now)
        }
        "thread.guest-share.close" => match share {
            None => Ok(thread.clone()),
            Some(_) => with_share(thread, Value::Null, now),
        },
        "thread.guest-share.redeem" => {
            let Some(share) = share else {
                return Err(failure("inactive").to_owned());
            };
            if share.get("id") != command.get("shareId") || is_expired(share, now) {
                return Err(failure("inactive").to_owned());
            }
            if share.get("guestName") != Some(&Value::Null) {
                return Err(failure("used").to_owned());
            }
            let mut next = match share.as_object() {
                Some(object) => object.clone(),
                None => return Err(String::new()),
            };
            next.insert(
                "guestName".to_owned(),
                command.get("guestName").cloned().unwrap_or(Value::Null),
            );
            with_share(thread, Value::Object(next), now)
        }
        "thread.guest-message.submit" => {
            let Some(share) = share else {
                return Err(failure("inactive").to_owned());
            };
            if share.get("id") != command.get("shareId")
                || share.get("guestName") == Some(&Value::Null)
                || is_expired(share, now)
            {
                return Err(failure("inactive").to_owned());
            }
            let pending_count = share_messages(share)
                .iter()
                .filter(|message| field_str(message, "status") == Some("pending"))
                .count();
            if pending_count >= GUEST_PENDING_MESSAGE_LIMIT {
                return Err(failure("busy").to_owned());
            }
            let attachments = match command.get("attachments") {
                Some(Value::Array(items)) => items.clone(),
                _ => Vec::new(),
            };
            let pending_bytes: f64 = pending_attachments(Some(share))
                .iter()
                .chain(attachments.iter())
                .map(|attachment| {
                    attachment
                        .get("sizeBytes")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0)
                })
                .sum();
            if !attachments.is_empty() && pending_bytes > GUEST_PENDING_ATTACHMENT_BYTES_LIMIT {
                return Err(failure("filesBusy").to_owned());
            }
            let mut new_message = Map::new();
            new_message.insert(
                "id".to_owned(),
                Value::String(field_string(command, "guestMessageId")),
            );
            new_message.insert(
                "text".to_owned(),
                Value::String(field_string(command, "text")),
            );
            new_message.insert("status".to_owned(), Value::String("pending".to_owned()));
            new_message.insert("submittedAt".to_owned(), Value::String(now.to_owned()));
            if !attachments.is_empty() {
                new_message.insert("attachments".to_owned(), Value::Array(attachments));
            }
            let mut messages = share_messages(share).to_vec();
            messages.push(Value::Object(new_message));
            let trimmed = trim_resolved(&messages);
            let mut next_share = match share.as_object() {
                Some(object) => object.clone(),
                None => return Err(String::new()),
            };
            next_share.insert("messages".to_owned(), Value::Array(trimmed));
            let guest_share = Value::Object(next_share);
            // A request needs the owner, so a settled thread comes back as a new message brings it.
            if field_str(thread, "settledOverride") == Some("settled") {
                let mut object = match thread.as_object() {
                    Some(object) => object.clone(),
                    None => return Err(String::new()),
                };
                object.insert("guestShare".to_owned(), guest_share);
                object.insert("settledOverride".to_owned(), Value::Null);
                object.insert("settledAt".to_owned(), Value::Null);
                object.insert("unsettledAt".to_owned(), Value::String(now.to_owned()));
                object.insert("updatedAt".to_owned(), Value::String(now.to_owned()));
                Ok(Value::Object(object))
            } else {
                with_share(thread, guest_share, now)
            }
        }
        "thread.guest-message.dismiss" => {
            let Some(share) = share else {
                return Err("This thread has no guest link.".to_owned());
            };
            let guest_message_id = field_string(command, "guestMessageId");
            let next = resolve_message(share, &guest_message_id, "dismissed")?;
            let mut object = match thread.as_object() {
                Some(object) => object.clone(),
                None => return Err(String::new()),
            };
            object.insert("guestShare".to_owned(), next);
            object.insert("updatedAt".to_owned(), Value::String(now.to_owned()));
            Ok(Value::Object(object))
        }
        _ => Err(String::new()),
    }
}

/// Marks a guest message sent. `text` is what the agent receives: it names the guest so the agent
/// does not mistake it for the owner's words, and so a guest cannot start a slash command.
/// `guest` lets clients show the guest's own text with their name beside it.
pub fn decide_guest_message_send(
    thread: &Value,
    guest_message_id: &str,
    now: &str,
) -> Result<(Value, String, Value), String> {
    let Some(share) = guest_share(thread) else {
        return Err("This thread has no guest link.".to_owned());
    };
    let name = match share.get("guestName") {
        Some(Value::String(name)) => name.clone(),
        _ => "Guest".to_owned(),
    };
    let message = share_messages(share)
        .iter()
        .find(|candidate| field_str(candidate, "id") == Some(guest_message_id));
    let guest_text = message
        .and_then(|message| field_str(message, "text"))
        .unwrap_or("")
        .to_owned();
    let next = resolve_message(share, guest_message_id, "sent")?;
    let mut object = match thread.as_object() {
        Some(object) => object.clone(),
        None => return Err(String::new()),
    };
    object.insert("guestShare".to_owned(), next);
    object.insert("updatedAt".to_owned(), Value::String(now.to_owned()));
    let text = format!("Message from guest {name}, sent by the owner:\n\n{guest_text}");
    let mut guest = Map::new();
    guest.insert(
        "guestMessageId".to_owned(),
        Value::String(guest_message_id.to_owned()),
    );
    guest.insert("name".to_owned(), Value::String(name));
    guest.insert("text".to_owned(), Value::String(guest_text));
    guest.insert(
        "shareId".to_owned(),
        share.get("id").cloned().unwrap_or(Value::Null),
    );
    Ok((Value::Object(object), text, Value::Object(guest)))
}

/// The owner cancelled a queued send, so the agent never got the message. It shows as dismissed,
/// which the guest can see, instead of sent with no reply ever coming. A share that changed since
/// the send is left alone.
pub fn guest_share_after_cancelled_send(thread: &Value, guest: &Value, now: &str) -> Value {
    let Some(share) = guest_share(thread) else {
        return thread.clone();
    };
    if share.get("id") != guest.get("shareId") {
        return thread.clone();
    }
    let guest_message_id = field_str(guest, "guestMessageId").unwrap_or("");
    let found = share_messages(share).iter().any(|message| {
        field_str(message, "id") == Some(guest_message_id)
            && field_str(message, "status") == Some("sent")
    });
    if !found {
        return thread.clone();
    }
    let messages: Vec<Value> = share_messages(share)
        .iter()
        .map(|candidate| {
            if field_str(candidate, "id") == Some(guest_message_id) {
                let mut object = match candidate.as_object() {
                    Some(object) => object.clone(),
                    None => Map::new(),
                };
                object.insert("status".to_owned(), Value::String("dismissed".to_owned()));
                Value::Object(object)
            } else {
                candidate.clone()
            }
        })
        .collect();
    let mut next_share = match share.as_object() {
        Some(object) => object.clone(),
        None => return thread.clone(),
    };
    next_share.insert("messages".to_owned(), Value::Array(messages));
    let mut object = match thread.as_object() {
        Some(object) => object.clone(),
        None => return thread.clone(),
    };
    object.insert("guestShare".to_owned(), Value::Object(next_share));
    object.insert("updatedAt".to_owned(), Value::String(now.to_owned()));
    Value::Object(object)
}

/// Guest attribution comes only from `decideGuestMessageSend`; a client cannot claim it.
pub fn without_guest_attribution(command: &Value) -> Value {
    let Some(command_object) = command.as_object() else {
        return command.clone();
    };
    let Some(context) = command_object.get("context").and_then(Value::as_object) else {
        return command.clone();
    };
    if !context.contains_key("guest") {
        return command.clone();
    }
    let mut next_context = context.clone();
    next_context.shift_remove("guest");
    let mut next_command = command_object.clone();
    next_command.insert("context".to_owned(), Value::Object(next_context));
    Value::Object(next_command)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    const NOW: &str = "2026-01-02T00:00:00.000Z";
    const EXPIRES: &str = "2026-01-03T00:00:00.000Z";

    fn share(id: &str, guest_name: Value, messages: Vec<Value>) -> Value {
        json!({
            "id": id,
            "host": "h",
            "createdAt": "2026-01-01T00:00:00.000Z",
            "expiresAt": EXPIRES,
            "guestName": guest_name,
            "messages": messages,
        })
    }

    fn thread(guest_share: Value) -> Value {
        json!({
            "id": "t1",
            "title": "Thread",
            "archivedAt": null,
            "settledOverride": null,
            "settledAt": null,
            "updatedAt": "2026-01-01T00:00:00.000Z",
            "guestShare": guest_share,
        })
    }

    fn pending_message(id: &str, text: &str, attachments: Value) -> Value {
        let mut message = json!({
            "id": id,
            "text": text,
            "status": "pending",
            "submittedAt": "2026-01-01T00:00:00.000Z",
        });
        if !attachments.is_null() {
            message["attachments"] = attachments;
        }
        message
    }

    #[test]
    fn exposes_guest_failure_messages() {
        assert_eq!(failure("inactive"), "This guest link is no longer active.");
        assert_eq!(failure("used"), "This guest link was already used.");
        assert_eq!(
            failure("busy"),
            "Wait for the owner to answer your earlier messages."
        );
        assert_eq!(
            failure("filesBusy"),
            "Wait for the owner to answer your earlier messages before you attach more files."
        );
        assert_eq!(failure("other"), "");
    }

    #[test]
    fn checks_expiry_at_the_exact_boundary() {
        let active = share("s1", Value::Null, vec![]);
        assert!(!is_expired(&active, "2026-01-02T23:59:59.999Z"));
        assert!(is_expired(&active, EXPIRES));
        assert!(is_expired(&active, "2026-01-03T00:00:00.001Z"));
        let mut invalid = active;
        invalid["expiresAt"] = json!("not a date");
        assert!(!is_expired(&invalid, NOW));
    }

    #[test]
    fn releases_attachments_of_dismissed_or_dropped_messages() {
        let before = share(
            "s1",
            Value::Null,
            vec![
                pending_message(
                    "g1",
                    "a",
                    json!([{"id": "a1", "sizeBytes": 1}, {"id": "a2", "sizeBytes": 1}]),
                ),
                json!({"id": "g0", "text": "old", "status": "sent", "attachments": [{"id": "a0"}]}),
            ],
        );
        let after = json!({
            "id": "s1",
            "host": "h",
            "createdAt": "2026-01-01T00:00:00.000Z",
            "expiresAt": EXPIRES,
            "guestName": null,
            "messages": [
                {"id": "g1", "text": "a", "status": "pending", "attachments": [{"id": "a1"}]},
                {"id": "g2", "text": "b", "status": "sent", "attachments": [{"id": "a2"}, {"id": "a3"}]},
                {"id": "g3", "text": "c", "status": "dismissed", "attachments": [{"id": "a4"}]}
            ],
        });
        // a1 is still pending, a2 is now held by a sent message; a3/a4 are not released because
        // releasing looks at attachments of the messages that were pending before.
        assert_eq!(
            released_guest_attachment_ids(Some(&before), Some(&after)),
            Vec::<String>::new()
        );
        let mut replaced = after.clone();
        replaced["id"] = json!("s2");
        assert_eq!(
            released_guest_attachment_ids(Some(&before), Some(&replaced)),
            vec!["a1".to_owned(), "a2".to_owned()]
        );
        assert_eq!(
            released_guest_attachment_ids(Some(&before), None),
            vec!["a1".to_owned(), "a2".to_owned()]
        );
        assert_eq!(
            released_guest_attachment_ids(None, Some(&before)),
            Vec::<String>::new()
        );
    }

    #[test]
    fn keeps_pending_messages_and_only_the_newest_resolved_ones() {
        let mut messages: Vec<Value> = (0..25)
            .map(|index| {
                json!({
                    "id": format!("s{index}"),
                    "text": "x",
                    "status": "sent",
                    "submittedAt": "2026-01-01T00:00:00.000Z"
                })
            })
            .collect();
        messages.push(pending_message("p1", "later", serde_json::Value::Null));
        let trimmed = trim_resolved(&messages);
        assert_eq!(trimmed.len(), 21);
        assert_eq!(trimmed[0]["id"], json!("s5"));
        assert_eq!(trimmed[19]["id"], json!("s24"));
        assert_eq!(trimmed[20]["id"], json!("p1"));
    }

    #[test]
    fn opens_a_guest_share() {
        let command = json!({
            "type": "thread.guest-share.open",
            "shareId": "s1",
            "host": "h",
            "expiresAt": EXPIRES,
        });
        let base = thread(Value::Null);
        let result = decide_guest_share_command(&base, &command, NOW);
        let expected = json!({
            "id": "t1",
            "title": "Thread",
            "archivedAt": null,
            "settledOverride": null,
            "settledAt": null,
            "updatedAt": NOW,
            "guestShare": {
                "id": "s1",
                "host": "h",
                "createdAt": NOW,
                "expiresAt": EXPIRES,
                "guestName": null,
                "messages": [],
            },
        });
        assert_eq!(result, Ok(expected));

        let mut archived = base.clone();
        archived["archivedAt"] = json!("2026-01-01T00:00:00.000Z");
        assert_eq!(
            decide_guest_share_command(&archived, &command, NOW),
            Err("Archived threads cannot be shared.".to_owned())
        );

        let waiting = thread(share(
            "old",
            Value::Null,
            vec![pending_message("g1", "hi", Value::Null)],
        ));
        assert_eq!(
            decide_guest_share_command(&waiting, &command, NOW),
            Err("Answer or dismiss waiting guest messages before replacing this link.".to_owned())
        );

        let resolved = thread(share(
            "old",
            Value::Null,
            vec![json!({"id": "g0", "text": "x", "status": "sent"})],
        ));
        let opened = decide_guest_share_command(&resolved, &command, NOW);
        let Ok(opened) = opened else {
            panic!("expected open to succeed");
        };
        assert_eq!(opened["guestShare"]["id"], json!("s1"));
        assert_eq!(opened["updatedAt"], json!(NOW));
    }

    #[test]
    fn closes_or_keeps_a_missing_share() {
        let command = json!({"type": "thread.guest-share.close"});
        let none = thread(Value::Null);
        assert_eq!(
            decide_guest_share_command(&none, &command, NOW),
            Ok(none.clone())
        );
        let opened = thread(share("s1", json!("Ada"), vec![]));
        let closed = decide_guest_share_command(&opened, &command, NOW);
        let Ok(closed) = closed else {
            panic!("expected close to succeed");
        };
        assert_eq!(closed["guestShare"], Value::Null);
        assert_eq!(closed["updatedAt"], json!(NOW));
    }

    #[test]
    fn redeems_a_link_once_and_not_after_expiry() {
        let base_thread = thread(share("s1", Value::Null, vec![]));
        let redeem = |share_id: &str, guest_name: &str| {
            json!({
                "type": "thread.guest-share.redeem",
                "shareId": share_id,
                "guestName": guest_name,
            })
        };
        assert_eq!(
            decide_guest_share_command(&thread(Value::Null), &redeem("s1", "Ada"), NOW),
            Err("This guest link is no longer active.".to_owned())
        );
        assert_eq!(
            decide_guest_share_command(&base_thread, &redeem("s2", "Ada"), NOW),
            Err("This guest link is no longer active.".to_owned())
        );
        assert_eq!(
            decide_guest_share_command(&base_thread, &redeem("s1", "Ada"), EXPIRES),
            Err("This guest link is no longer active.".to_owned())
        );
        let result = decide_guest_share_command(&base_thread, &redeem("s1", "Ada"), NOW);
        let Ok(result) = result else {
            panic!("expected redeem to succeed");
        };
        assert_eq!(result["guestShare"]["guestName"], json!("Ada"));
        assert_eq!(result["updatedAt"], json!(NOW));

        let used = thread(share("s1", json!("Ada"), vec![]));
        assert_eq!(
            decide_guest_share_command(&used, &redeem("s1", "Grace"), NOW),
            Err("This guest link was already used.".to_owned())
        );
    }

    fn submit_message(
        share_id: &str,
        guest_message_id: &str,
        text: &str,
        attachments: Value,
    ) -> Value {
        let mut command = json!({
            "type": "thread.guest-message.submit",
            "shareId": share_id,
            "guestMessageId": guest_message_id,
            "text": text,
        });
        if !attachments.is_null() {
            command["attachments"] = attachments;
        }
        command
    }

    #[test]
    fn submits_guest_messages_with_limits() {
        let simplest = thread(share("s1", json!("Ada"), vec![]));
        assert_eq!(
            decide_guest_share_command(
                &thread(Value::Null),
                &submit_message("s1", "g1", "hi", Value::Null),
                NOW
            ),
            Err("This guest link is no longer active.".to_owned())
        );
        assert_eq!(
            decide_guest_share_command(
                &simplest,
                &submit_message("s2", "g1", "hi", Value::Null),
                NOW
            ),
            Err("This guest link is no longer active.".to_owned())
        );
        assert_eq!(
            decide_guest_share_command(
                &thread(share("s1", Value::Null, vec![])),
                &submit_message("s1", "g1", "hi", Value::Null),
                NOW
            ),
            Err("This guest link is no longer active.".to_owned())
        );
        assert_eq!(
            decide_guest_share_command(
                &simplest,
                &submit_message("s1", "g1", "hi", Value::Null),
                EXPIRES
            ),
            Err("This guest link is no longer active.".to_owned())
        );

        let result = decide_guest_share_command(
            &simplest,
            &submit_message("s1", "g1", "hi", Value::Null),
            NOW,
        );
        let Ok(result) = result else {
            panic!("expected submit to succeed");
        };
        assert_eq!(
            result["guestShare"]["messages"],
            json!([{
                "id": "g1",
                "text": "hi",
                "status": "pending",
                "submittedAt": NOW
            }])
        );
        assert_eq!(result["updatedAt"], json!(NOW));

        let three_pending = share(
            "s1",
            json!("Ada"),
            vec![
                pending_message("g1", "a", Value::Null),
                pending_message("g2", "b", Value::Null),
                pending_message("g3", "c", Value::Null),
            ],
        );
        assert_eq!(
            decide_guest_share_command(
                &thread(three_pending),
                &submit_message("s1", "g4", "d", Value::Null),
                NOW
            ),
            Err("Wait for the owner to answer your earlier messages.".to_owned())
        );

        let big = json!([{"id": "a1", "sizeBytes": 20.0 * 1024.0 * 1024.0}]);
        let with_pending_files = share("s1", json!("Ada"), vec![pending_message("g1", "a", big)]);
        assert_eq!(
            decide_guest_share_command(
                &thread(with_pending_files.clone()),
                &submit_message("s1", "g2", "b", json!([{"id": "a2", "sizeBytes": 1}])),
                NOW
            ),
            Err(
                "Wait for the owner to answer your earlier messages before you attach more files."
                    .to_owned()
            )
        );
        let with_files = decide_guest_share_command(
            &thread(with_pending_files),
            &submit_message("s1", "g2", "b", json!([{"id": "a2", "sizeBytes": 1}])),
            NOW,
        );
        // 20 MiB of pending files plus one byte is over the 20 MiB limit, so even an allowed size
        // case is only possible when there are no existing pending attachments.
        assert!(with_files.is_err());
        let attached = decide_guest_share_command(
            &simplest,
            &submit_message("s1", "g1", "hi", json!([{"id": "a1", "sizeBytes": 3}])),
            NOW,
        );
        let Ok(attached) = attached else {
            panic!("expected attached submit to succeed");
        };
        assert_eq!(
            attached["guestShare"]["messages"][0]["attachments"],
            json!([{"id": "a1", "sizeBytes": 3}])
        );
    }

    #[test]
    fn submitting_unsettles_a_settled_thread() {
        let mut settled = thread(share("s1", json!("Ada"), vec![]));
        settled["settledOverride"] = json!("settled");
        settled["settledAt"] = json!("2026-01-01T12:00:00.000Z");
        let result = decide_guest_share_command(
            &settled,
            &submit_message("s1", "g1", "back", Value::Null),
            NOW,
        );
        let Ok(result) = result else {
            panic!("expected submit to succeed");
        };
        assert_eq!(result["settledOverride"], Value::Null);
        assert_eq!(result["settledAt"], Value::Null);
        assert_eq!(result["unsettledAt"], json!(NOW));
        assert_eq!(result["updatedAt"], json!(NOW));
        assert_eq!(result["guestShare"]["messages"][0]["id"], json!("g1"));
    }

    #[test]
    fn dismisses_pending_messages_only() {
        let dismiss =
            |id: &str| json!({"type": "thread.guest-message.dismiss", "guestMessageId": id});
        assert_eq!(
            decide_guest_share_command(&thread(Value::Null), &dismiss("g1"), NOW),
            Err("This thread has no guest link.".to_owned())
        );
        let with_messages = thread(share(
            "s1",
            json!("Ada"),
            vec![pending_message("g1", "hi", Value::Null)],
        ));
        assert_eq!(
            decide_guest_share_command(&with_messages, &dismiss("missing"), NOW),
            Err("Guest message missing is not pending.".to_owned())
        );
        let mut sent_message = pending_message("g2", "old", Value::Null);
        sent_message["status"] = json!("sent");
        let mixed = thread(share("s1", json!("Ada"), vec![sent_message]));
        assert_eq!(
            decide_guest_share_command(&mixed, &dismiss("g2"), NOW),
            Err("Guest message g2 is not pending.".to_owned())
        );
        let result = decide_guest_share_command(&with_messages, &dismiss("g1"), NOW);
        let Ok(result) = result else {
            panic!("expected dismiss to succeed");
        };
        assert_eq!(
            result["guestShare"]["messages"][0],
            json!({
                "id": "g1",
                "text": "hi",
                "status": "dismissed",
                "submittedAt": "2026-01-01T00:00:00.000Z"
            })
        );
        assert_eq!(result["updatedAt"], json!(NOW));
    }

    #[test]
    fn trades_a_pending_message_for_the_agent_text() {
        let pending = thread(share(
            "s1",
            json!("Ada"),
            vec![pending_message("g1", "Please check", Value::Null)],
        ));
        let result = decide_guest_message_send(&pending, "g1", NOW);
        let Ok((next_thread, text, guest)) = result else {
            panic!("expected send to succeed");
        };
        assert_eq!(
            text,
            "Message from guest Ada, sent by the owner:\n\nPlease check"
        );
        assert_eq!(
            guest,
            json!({
                "guestMessageId": "g1",
                "name": "Ada",
                "text": "Please check",
                "shareId": "s1"
            })
        );
        assert_eq!(next_thread["updatedAt"], json!(NOW));
        assert_eq!(
            next_thread["guestShare"]["messages"][0]["status"],
            json!("sent")
        );

        let unnamed = thread(share(
            "s1",
            Value::Null,
            vec![pending_message("g1", "Hello", Value::Null)],
        ));
        let unnamed_result = decide_guest_message_send(&unnamed, "g1", NOW);
        let Ok((_, unnamed_text, unnamed_guest)) = unnamed_result else {
            panic!("expected unnamed send to succeed");
        };
        assert_eq!(
            unnamed_text,
            "Message from guest Guest, sent by the owner:\n\nHello"
        );
        assert_eq!(unnamed_guest["name"], json!("Guest"));
        assert_eq!(
            decide_guest_message_send(&thread(Value::Null), "g1", NOW),
            Err("This thread has no guest link.".to_owned())
        );
        assert_eq!(
            decide_guest_message_send(&pending, "missing", NOW),
            Err("Guest message missing is not pending.".to_owned())
        );
    }

    #[test]
    fn dismisses_a_sent_message_after_a_cancelled_send() {
        let sent = thread(share(
            "s1",
            json!("Ada"),
            vec![
                json!({"id": "g1", "text": "hi", "status": "sent"}),
                json!({"id": "g2", "text": "yo", "status": "pending"}),
            ],
        ));
        let guest = json!({"guestMessageId": "g1", "shareId": "s1"});
        let result = guest_share_after_cancelled_send(&sent, &guest, NOW);
        assert_eq!(
            result["guestShare"]["messages"][0]["status"],
            json!("dismissed")
        );
        assert_eq!(
            result["guestShare"]["messages"][1]["status"],
            json!("pending")
        );
        assert_eq!(result["updatedAt"], json!(NOW));

        assert_eq!(
            guest_share_after_cancelled_send(&thread(Value::Null), &guest, NOW),
            thread(Value::Null)
        );
        let other_share = json!({"guestMessageId": "g1", "shareId": "s2"});
        assert_eq!(
            guest_share_after_cancelled_send(&sent, &other_share, NOW),
            sent
        );
        let pending_guest = json!({"guestMessageId": "g2", "shareId": "s1"});
        assert_eq!(
            guest_share_after_cancelled_send(&sent, &pending_guest, NOW),
            sent
        );
    }

    #[test]
    fn strips_guest_attribution_from_commands() {
        let no_context = json!({"type": "thread.send", "text": "hi"});
        assert_eq!(without_guest_attribution(&no_context), no_context);
        let plain_context = json!({"type": "thread.send", "context": {"projectId": "p1"}});
        assert_eq!(without_guest_attribution(&plain_context), plain_context);
        let with_guest = json!({
            "type": "thread.send",
            "text": "hi",
            "context": {"guest": {"shareId": "s1"}, "projectId": "p1"}
        });
        let stripped = without_guest_attribution(&with_guest);
        assert_eq!(
            stripped,
            json!({
                "type": "thread.send",
                "text": "hi",
                "context": {"projectId": "p1"}
            })
        );
        let first = json!({"context": {"guest": {}, "version": 1, "records": [], "links": []}});
        assert_eq!(
            without_guest_attribution(&first).to_string(),
            r#"{"context":{"version":1,"records":[],"links":[]}}"#
        );
        let null_guest = json!({"context": {"guest": null, "projectId": "p1"}});
        assert_eq!(
            without_guest_attribution(&null_guest),
            json!({"context": {"projectId": "p1"}})
        );
    }
}
