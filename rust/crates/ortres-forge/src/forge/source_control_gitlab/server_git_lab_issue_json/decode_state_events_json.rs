//! `decodeStateEventsJson`: issue closes and reopens from GitLab's resource state events.

use serde_json::{Value, json};

use crate::server_git_lab_issue_json::{
    DecodeFailure, decode_state_event_entry, decode_unknown_list, to_actor,
};

/// Closes and reopens. Only GitLab before 13.2 recorded these as system notes.
pub fn decode_state_events_json(raw: &str) -> Result<Vec<Value>, DecodeFailure> {
    let rows = decode_unknown_list(raw)?;
    let mut events = Vec::new();
    for entry in &rows {
        let Ok(event) = decode_state_event_entry(entry) else {
            continue;
        };
        if event.state != "closed" && event.state != "reopened" {
            continue;
        }
        events.push(json!({
            "id": format!("state-{}", event.id),
            "kind": event.state,
            "actor": to_actor(event.user.as_ref()),
            "createdAt": event.created_at,
            "detail": null,
        }));
    }
    Ok(events)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn maps_closed_and_reopened_state_events_and_skips_the_rest() {
        let events = decode_state_events_json(
            &json!([
                {
                    "id": 4,
                    "state": "closed",
                    "created_at": "2026-07-01T02:00:00Z",
                    "user": {"username": " theo ", "name": null}
                },
                {
                    "id": 5,
                    "state": "reopened",
                    "created_at": "2026-07-01T03:00:00Z",
                    "user": null
                },
                {
                    "id": 6,
                    "state": "locked",
                    "created_at": "2026-07-01T04:00:00Z"
                },
                {"id": "bad", "state": "closed", "created_at": "t"}
            ])
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            events,
            vec![
                json!({
                    "id": "state-4",
                    "kind": "closed",
                    "actor": {"login": "theo", "name": null, "avatarUrl": null},
                    "createdAt": "2026-07-01T02:00:00Z",
                    "detail": null,
                }),
                json!({
                    "id": "state-5",
                    "kind": "reopened",
                    "actor": null,
                    "createdAt": "2026-07-01T03:00:00Z",
                    "detail": null,
                }),
            ]
        );
        assert_eq!(
            decode_state_events_json("{").unwrap_err(),
            json!({"message": "ParseError"})
        );
        assert_eq!(
            decode_state_events_json("{}").unwrap_err(),
            json!({"message": "SchemaError"})
        );
    }
}
