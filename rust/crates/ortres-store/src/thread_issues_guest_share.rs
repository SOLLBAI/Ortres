//! Decode and re-encode a thread's linked tracker issues and guest share, matching
//! `packages/contracts/src/issue.ts` (`ThreadIssueLink`) and
//! `packages/contracts/src/guestShare.ts`.

use serde_json::{Map, Value};

use crate::payload_scalars::trimmed_non_empty;
use crate::turn_item_payload::chat_attachment;

fn required_id(object: &Map<String, Value>, key: &str) -> Option<String> {
    trimmed_non_empty(object.get(key)?)
}

fn required_string(object: &Map<String, Value>, key: &str) -> Option<String> {
    match object.get(key)? {
        Value::String(text) => Some(text.clone()),
        _ => None,
    }
}

fn is_issue_tracker_kind(value: &str) -> bool {
    let bytes = value.as_bytes();
    if value.len() > 64 {
        return false;
    }
    let Some(first) = bytes.first() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    bytes.get(1..).is_some_and(|rest| {
        rest.iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
    })
}

fn normalize_issue_link(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let tracker = required_id(object, "tracker")?;
    if !is_issue_tracker_kind(&tracker) {
        return None;
    }
    let host = required_id(object, "host")?;
    let scope = required_id(object, "scope")?;
    let key = required_id(object, "key")?;
    let project_id = required_id(object, "projectId")?;
    let url = required_id(object, "url")?;
    let source = match object.get("source")?.as_str()? {
        "manual" => "manual",
        "agent" => "agent",
        _ => return None,
    };
    let linked_at = required_string(object, "linkedAt")?;
    let display_key = required_id(object, "displayKey")?;
    let title = required_id(object, "title")?;
    let mut out = Map::new();
    out.insert("tracker".to_string(), Value::String(tracker));
    out.insert("host".to_string(), Value::String(host));
    out.insert("scope".to_string(), Value::String(scope));
    out.insert("key".to_string(), Value::String(key));
    out.insert("projectId".to_string(), Value::String(project_id));
    out.insert("url".to_string(), Value::String(url));
    out.insert("source".to_string(), Value::String(source.to_string()));
    out.insert("linkedAt".to_string(), Value::String(linked_at));
    out.insert("displayKey".to_string(), Value::String(display_key));
    out.insert("title".to_string(), Value::String(title));
    Some(Value::Object(out))
}

/// An array of `ThreadIssueLink`, decode then encode.
pub fn normalize_issues(value: &Value) -> Option<Value> {
    let Value::Array(items) = value else {
        return None;
    };
    let mut links = Vec::with_capacity(items.len());
    for item in items {
        links.push(normalize_issue_link(item)?);
    }
    Some(Value::Array(links))
}

fn normalize_guest_message(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let id = required_id(object, "id")?;
    let text = required_string(object, "text")?;
    let status = match object.get("status")?.as_str()? {
        "pending" => "pending",
        "sent" => "sent",
        "dismissed" => "dismissed",
        _ => return None,
    };
    let submitted_at = required_string(object, "submittedAt")?;
    let mut out = Map::new();
    out.insert("id".to_string(), Value::String(id));
    out.insert("text".to_string(), Value::String(text));
    out.insert("status".to_string(), Value::String(status.to_string()));
    out.insert("submittedAt".to_string(), Value::String(submitted_at));
    if let Some(attachments) = object.get("attachments") {
        let attachments = attachments
            .as_array()?
            .iter()
            .map(|attachment| chat_attachment(attachment).ok())
            .collect::<Option<Vec<_>>>()?;
        out.insert("attachments".to_string(), Value::Array(attachments));
    }
    Some(Value::Object(out))
}

/// `ThreadGuestShare` decode then encode (`null` is not accepted here; the caller handles `null`).
pub fn normalize_guest_share(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let id = required_id(object, "id")?;
    let host = required_id(object, "host")?;
    let created_at = required_string(object, "createdAt")?;
    let expires_at = required_string(object, "expiresAt")?;
    let guest_name = match object.get("guestName")? {
        Value::Null => Value::Null,
        Value::String(_) => Value::String(required_id(object, "guestName")?),
        _ => return None,
    };
    let messages_value = match object.get("messages")? {
        Value::Array(items) => items,
        _ => return None,
    };
    let mut messages = Vec::with_capacity(messages_value.len());
    for message in messages_value {
        messages.push(normalize_guest_message(message)?);
    }
    let mut out = Map::new();
    out.insert("id".to_string(), Value::String(id));
    out.insert("host".to_string(), Value::String(host));
    out.insert("createdAt".to_string(), Value::String(created_at));
    out.insert("expiresAt".to_string(), Value::String(expires_at));
    out.insert("guestName".to_string(), guest_name);
    out.insert("messages".to_string(), Value::Array(messages));
    Some(Value::Object(out))
}

/// `pendingGuestMessageCount` for a normalized share, or `0` for `None`/`null`.
pub fn pending_guest_message_count(share: Option<&Value>) -> i64 {
    let Some(Value::Object(object)) = share else {
        return 0;
    };
    let Some(Value::Array(messages)) = object.get("messages") else {
        return 0;
    };
    let count = messages
        .iter()
        .filter(|message| message.get("status").and_then(Value::as_str) == Some("pending"))
        .count();
    i64::try_from(count).unwrap_or(i64::MAX)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn compact(value: Value) -> String {
        serde_json::to_string(&value).unwrap()
    }

    fn issue_link() -> Value {
        json!({
            "tracker": "github",
            "host": " github.com ",
            "scope": "o/r",
            "key": "12",
            "projectId": "p1",
            "url": "https://github.com/o/r/issues/12",
            "source": "agent",
            "linkedAt": "2026-01-01T00:00:00Z",
            "displayKey": "#12",
            "title": " Bug ",
            "extra": 1
        })
    }

    fn guest_share() -> Value {
        json!({
            "id": " gs ",
            "host": " h.example ",
            "createdAt": "c",
            "expiresAt": "e",
            "guestName": null,
            "messages": [
                {"id": "g1", "text": " hi ", "status": "pending", "submittedAt": "2026-01-01T00:00:00Z"},
                {"id": "g2", "text": " hi ", "status": "sent", "submittedAt": "2026-01-01T00:00:00Z", "attachments": []}
            ]
        })
    }

    #[test]
    fn normalizes_linked_issues() {
        assert_eq!(compact(normalize_issues(&json!([])).unwrap()), "[]");
        assert_eq!(
            compact(normalize_issues(&json!([issue_link()])).unwrap()),
            r##"[{"tracker":"github","host":"github.com","scope":"o/r","key":"12","projectId":"p1","url":"https://github.com/o/r/issues/12","source":"agent","linkedAt":"2026-01-01T00:00:00Z","displayKey":"#12","title":"Bug"}]"##
        );
        let mut upper = issue_link();
        upper["tracker"] = json!("GitHub");
        assert_eq!(normalize_issues(&json!([upper])), None);
        assert_eq!(normalize_issues(&json!({})), None);
    }

    #[test]
    fn normalizes_guest_shares() {
        let share = guest_share();
        assert_eq!(
            compact(normalize_guest_share(&share).unwrap()),
            r#"{"id":"gs","host":"h.example","createdAt":"c","expiresAt":"e","guestName":null,"messages":[{"id":"g1","text":" hi ","status":"pending","submittedAt":"2026-01-01T00:00:00Z"},{"id":"g2","text":" hi ","status":"sent","submittedAt":"2026-01-01T00:00:00Z","attachments":[]}]}"#
        );
        assert_eq!(pending_guest_message_count(Some(&share)), 1);

        let mut bad_status = guest_share();
        bad_status["messages"][0]["status"] = json!("queued");
        assert_eq!(normalize_guest_share(&bad_status), None);

        let mut blank_name = guest_share();
        blank_name["guestName"] = json!(" ");
        assert_eq!(normalize_guest_share(&blank_name), None);

        let mut named = guest_share();
        named["guestName"] = json!(" Ann ");
        assert_eq!(
            compact(normalize_guest_share(&named).unwrap()),
            r#"{"id":"gs","host":"h.example","createdAt":"c","expiresAt":"e","guestName":"Ann","messages":[{"id":"g1","text":" hi ","status":"pending","submittedAt":"2026-01-01T00:00:00Z"},{"id":"g2","text":" hi ","status":"sent","submittedAt":"2026-01-01T00:00:00Z","attachments":[]}]}"#
        );

        let mut attached = guest_share();
        attached["messages"][0]["attachments"] = json!([{
            "type": "file",
            "id": "a",
            "name": "n",
            "mimeType": "text/plain",
            "sizeBytes": 3
        }]);
        assert_eq!(
            normalize_guest_share(&attached).unwrap()["messages"][0]["attachments"],
            attached["messages"][0]["attachments"]
        );
        attached["messages"][0]["attachments"][0]["sizeBytes"] = json!(0);
        assert_eq!(normalize_guest_share(&attached), None);

        assert_eq!(normalize_guest_share(&Value::Null), None);

        let two_pending = json!({
            "id": "gs",
            "host": "h",
            "createdAt": "c",
            "expiresAt": "e",
            "guestName": null,
            "messages": [
                {"id": "a", "text": "", "status": "pending", "submittedAt": "t"},
                {"id": "b", "text": "", "status": "pending", "submittedAt": "t"},
                {"id": "c", "text": "", "status": "sent", "submittedAt": "t"}
            ]
        });
        assert_eq!(pending_guest_message_count(Some(&two_pending)), 2);
        assert_eq!(pending_guest_message_count(None), 0);
        assert_eq!(pending_guest_message_count(Some(&Value::Null)), 0);
    }
}
