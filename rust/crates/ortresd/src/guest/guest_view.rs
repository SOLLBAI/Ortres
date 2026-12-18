#![allow(dead_code)]

use serde_json::{Map, Value};

/// `guestThreadModel`: the thread's model as the owner's composer labels it, from the configured
/// providers. `selection` is `{instanceId, model}`; `providers` are `ServerProvider` objects.
pub fn guest_thread_model(selection: &Value, providers: &[Value]) -> Value {
    let instance_id = selection
        .get("instanceId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let model_slug = selection
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let provider = providers
        .iter()
        .find(|candidate| candidate.get("instanceId").and_then(Value::as_str) == Some(instance_id));
    let model = provider.and_then(|provider| {
        provider
            .get("models")
            .and_then(Value::as_array)
            .and_then(|models| {
                models.iter().find(|candidate| {
                    candidate.get("slug").and_then(Value::as_str) == Some(model_slug)
                })
            })
    });

    let mut out = Map::new();
    out.insert(
        "driver".to_owned(),
        provider
            .and_then(|provider| provider.get("driver"))
            .and_then(Value::as_str)
            .map_or(Value::Null, |driver| Value::String(driver.to_owned())),
    );
    out.insert(
        "name".to_owned(),
        model
            .and_then(|model| model.get("name"))
            .and_then(Value::as_str)
            .map_or_else(
                || Value::String(model_slug.to_owned()),
                |name| Value::String(name.to_owned()),
            ),
    );
    if let Some(short_name) = model.and_then(|model| model.get("shortName")) {
        out.insert("shortName".to_owned(), short_name.clone());
    }
    if let Some(sub_provider) = model.and_then(|model| model.get("subProvider")) {
        out.insert("subProvider".to_owned(), sub_provider.clone());
    }
    Value::Object(out)
}

/// `guestShareView`: the share as its guest sees it, or `null` before the guest has joined.
pub fn guest_share_view(thread: &Value, model: &Value) -> Value {
    let Some(share) = thread.get("guestShare").and_then(Value::as_object) else {
        return Value::Null;
    };
    let Some(guest_name) = share.get("guestName").and_then(Value::as_str) else {
        return Value::Null;
    };
    let mut out = Map::new();
    out.insert(
        "shareId".to_owned(),
        share.get("id").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "title".to_owned(),
        thread.get("title").cloned().unwrap_or(Value::Null),
    );
    out.insert("guestName".to_owned(), Value::String(guest_name.to_owned()));
    out.insert(
        "expiresAt".to_owned(),
        share.get("expiresAt").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "messages".to_owned(),
        share.get("messages").cloned().unwrap_or(Value::Null),
    );
    out.insert("model".to_owned(), model.clone());
    Value::Object(out)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn names_the_model_as_the_owners_picker_does() {
        let providers = vec![json!({
            "instanceId": "claude-work",
            "driver": "claudeAgent",
            "models": [{
                "slug": "claude-opus",
                "name": "Claude Opus",
                "shortName": "Opus",
                "isCustom": false,
                "capabilities": null
            }]
        })];
        assert_eq!(
            guest_thread_model(
                &json!({"instanceId": "claude-work", "model": "claude-opus"}),
                &providers
            ),
            json!({
                "driver": "claudeAgent",
                "name": "Claude Opus",
                "shortName": "Opus"
            })
        );
    }

    #[test]
    fn falls_back_to_the_model_id_when_it_is_not_listed() {
        let providers = vec![json!({
            "instanceId": "claude-work",
            "driver": "claudeAgent",
            "models": [{
                "slug": "claude-opus",
                "name": "Claude Opus",
                "shortName": "Opus",
                "isCustom": false,
                "capabilities": null
            }]
        })];
        assert_eq!(
            guest_thread_model(
                &json!({"instanceId": "removed", "model": "gpt-5"}),
                &providers
            ),
            json!({"driver": null, "name": "gpt-5"})
        );
    }

    #[test]
    fn hides_the_share_before_the_guest_has_joined() {
        let model = json!({"driver": null, "name": "gpt-5"});
        assert_eq!(
            guest_share_view(&json!({"title": "T"}), &model),
            Value::Null
        );
        assert_eq!(
            guest_share_view(
                &json!({
                    "title": "T",
                    "guestShare": {"id": "s", "guestName": null, "expiresAt": "e", "messages": []}
                }),
                &model
            ),
            Value::Null
        );
    }

    #[test]
    fn hides_the_share_when_guest_name_is_missing_or_not_a_string() {
        let model = json!({"driver": null, "name": "gpt-5"});
        assert_eq!(
            guest_share_view(
                &json!({
                    "title": "T",
                    "guestShare": {
                        "id": "s",
                        "expiresAt": "e",
                        "messages": [{"id": "m1"}]
                    }
                }),
                &model
            ),
            Value::Null
        );
        assert_eq!(
            guest_share_view(
                &json!({
                    "title": "T",
                    "guestShare": {
                        "id": "s",
                        "guestName": 42,
                        "expiresAt": "e",
                        "messages": [{"id": "m1"}]
                    }
                }),
                &model
            ),
            Value::Null
        );
        assert_eq!(
            guest_share_view(
                &json!({
                    "title": "T",
                    "guestShare": {
                        "id": "s",
                        "guestName": [],
                        "expiresAt": "e",
                        "messages": [{"id": "m1"}]
                    }
                }),
                &model
            ),
            Value::Null
        );
    }

    #[test]
    fn shows_the_share_to_a_joined_guest() {
        let model = json!({"driver": "claudeAgent", "name": "Claude Opus"});
        assert_eq!(
            guest_share_view(
                &json!({
                    "title": "Plan",
                    "guestShare": {
                        "id": "share-1",
                        "guestName": "Guest",
                        "expiresAt": "2026-01-01T00:00:00.000Z",
                        "messages": [{"id": "m1"}]
                    }
                }),
                &model
            ),
            json!({
                "shareId": "share-1",
                "title": "Plan",
                "guestName": "Guest",
                "expiresAt": "2026-01-01T00:00:00.000Z",
                "messages": [{"id": "m1"}],
                "model": {"driver": "claudeAgent", "name": "Claude Opus"}
            })
        );
    }
}
