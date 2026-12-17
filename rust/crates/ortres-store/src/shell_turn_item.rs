use serde_json::{Map, Value};

use crate::payload_scalars::{
    iso_millis, iso_time, non_negative_int, positive_int, provider_slug, trimmed_non_empty,
};

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderFailure {
    pub class: String,
    pub message: String,
    pub code: Option<String>,
    pub retryable: Option<bool>,
    /// `resetAt`, copied as stored; `None` when absent or `null`.
    pub reset_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ShellTurnItemDetail {
    Error { failure: ProviderFailure },
    SecretRequest,
    LinkRequest,
    // O28 (#1266) adds the work variants.
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShellTurnItem {
    pub id: String,
    pub thread_id: String,
    pub run_id: Option<String>,
    pub node_id: Option<String>,
    pub provider_thread_id: Option<String>,
    /// `nativeItemRef.nativeId`; `None` when the ref or its id is `null`.
    pub native_id: Option<String>,
    pub ordinal: i64,
    pub status: String,
    /// Not trimmed.
    pub title: Option<String>,
    /// Canonical `iso_time` text.
    pub started_at: Option<String>,
    pub updated_at: String,
    /// The stored `type`.
    pub item_type: String,
    pub detail: ShellTurnItemDetail,
}

fn nullable_id(value: Option<&Value>) -> Option<Option<String>> {
    match value? {
        Value::Null => Some(None),
        other => trimmed_non_empty(other).map(Some),
    }
}

fn nullable_iso(value: Option<&Value>) -> Option<Option<String>> {
    match value? {
        Value::Null => Some(None),
        other => iso_time(other).map(Some),
    }
}

fn validate_native_ref(value: &Value) -> Option<Option<String>> {
    match value {
        Value::Null => Some(None),
        Value::Object(object) => {
            provider_slug(object.get("driver")?)?;
            let native_id = match object.get("nativeId")? {
                Value::Null => None,
                other => Some(trimmed_non_empty(other)?),
            };
            let strength = object.get("strength")?.as_str()?;
            if !matches!(strength, "strong" | "weak" | "none") {
                return None;
            }
            if let Some(fingerprint) = object.get("fingerprint") {
                trimmed_non_empty(fingerprint)?;
            }
            if let Some(ordinal) = object.get("ordinal") {
                non_negative_int(ordinal)?;
            }
            Some(native_id)
        }
        _ => None,
    }
}

fn validate_status(status: &str) -> bool {
    matches!(
        status,
        "idle"
            | "pending"
            | "running"
            | "waiting"
            | "completed"
            | "failed"
            | "cancelled"
            | "interrupted"
    )
}

fn decode_failure(value: &Value) -> Option<ProviderFailure> {
    let object = value.as_object()?;
    let class = object.get("class")?.as_str()?;
    if !matches!(
        class,
        "usage_limit"
            | "provider_error"
            | "transport_error"
            | "permission_error"
            | "validation_error"
            | "unknown"
    ) {
        return None;
    }
    let message = trimmed_non_empty(object.get("message")?)?;
    if message.encode_utf16().count() > 4_096 {
        return None;
    }
    let code = match object.get("code")? {
        Value::Null => None,
        other => {
            let code = trimmed_non_empty(other)?;
            if code.encode_utf16().count() > 128 {
                return None;
            }
            Some(code)
        }
    };
    let retryable = match object.get("retryable")? {
        Value::Null => None,
        Value::Bool(flag) => Some(*flag),
        _ => return None,
    };
    let reset_at = match object.get("resetAt") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        _ => return None,
    };
    if let Some(retry) = object.get("retry") {
        let retry = retry.as_object()?;
        positive_int(retry.get("attempt")?)?;
        match retry.get("maxAttempts")? {
            Value::Null => {}
            other => {
                positive_int(other)?;
            }
        }
        match retry.get("retryDelayMs")? {
            Value::Null => {}
            other => {
                non_negative_int(other)?;
            }
        }
    }
    Some(ProviderFailure {
        class: class.to_owned(),
        message,
        code,
        retryable,
        reset_at,
    })
}

fn is_valid_access(value: &Value) -> bool {
    value.as_str().is_some_and(|access| {
        matches!(
            access,
            "read-only" | "approval-required" | "auto-accept-edits" | "auto" | "full-access"
        )
    })
}

fn decode_secret_request_fields(object: &Map<String, Value>) -> Option<()> {
    trimmed_non_empty(object.get("label")?)?;
    object.get("reason")?.as_str()?;
    if let Some(value) = object.get("url") {
        value.as_str()?;
    }
    if let Some(value) = object.get("placeholder") {
        value.as_str()?;
    }
    if let Some(value) = object.get("delivery")
        && value.as_str()? != "file"
    {
        return None;
    }
    if let Some(fields) = object.get("fields") {
        for field in fields.as_array()? {
            let field = field.as_object()?;
            trimmed_non_empty(field.get("name")?)?;
            trimmed_non_empty(field.get("label")?)?;
            if let Some(placeholder) = field.get("placeholder") {
                placeholder.as_str()?;
            }
            if let Some(secret) = field.get("secret") {
                secret.as_bool()?;
            }
        }
    }
    let status = object.get("secretStatus")?.as_str()?;
    if !matches!(status, "pending" | "saved" | "declined" | "cancelled") {
        return None;
    }
    Some(())
}

fn decode_link_request_fields(object: &Map<String, Value>) -> Option<()> {
    if let Some(value) = object.get("url") {
        trimmed_non_empty(value)?;
    }
    object.get("reason")?.as_str()?;
    if let Some(value) = object.get("environmentId") {
        trimmed_non_empty(value)?;
    }
    if let Some(value) = object.get("label") {
        value.as_str()?;
    }
    if let Some(value) = object.get("hint") {
        value.as_str()?;
    }
    if let Some(value) = object.get("requestedAccess")
        && !is_valid_access(value)
    {
        return None;
    }
    let status = object.get("linkStatus")?.as_str()?;
    if !matches!(
        status,
        "pending" | "linked" | "declined" | "cancelled" | "failed"
    ) {
        return None;
    }
    if let Some(value) = object.get("linkedEnvironmentId") {
        trimmed_non_empty(value)?;
    }
    if let Some(value) = object.get("linkedLabel") {
        value.as_str()?;
    }
    if let Some(value) = object.get("linkedAccess")
        && !is_valid_access(value)
    {
        return None;
    }
    if let Some(value) = object.get("failure") {
        value.as_str()?;
    }
    Some(())
}

/// `None` when the text is not JSON, a checked field is invalid, or the `type` is not handled yet.
pub fn decode_shell_turn_item(payload_json: &str) -> Option<ShellTurnItem> {
    let value: Value = serde_json::from_str(payload_json).ok()?;
    let object = value.as_object()?;

    let id = trimmed_non_empty(object.get("id")?)?;
    let thread_id = trimmed_non_empty(object.get("threadId")?)?;
    let run_id = nullable_id(object.get("runId"))?;
    let node_id = nullable_id(object.get("nodeId"))?;
    let provider_thread_id = nullable_id(object.get("providerThreadId"))?;
    let _provider_turn_id = nullable_id(object.get("providerTurnId"))?;
    let native_id = validate_native_ref(object.get("nativeItemRef")?)?;
    let _parent_item_id = nullable_id(object.get("parentItemId"))?;
    let ordinal = non_negative_int(object.get("ordinal")?)?;
    let status = object.get("status")?.as_str()?;
    if !validate_status(status) {
        return None;
    }
    let title = match object.get("title")? {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        _ => return None,
    };
    let started_at = nullable_iso(object.get("startedAt"))?;
    let _completed_at = nullable_iso(object.get("completedAt"))?;
    let updated_at = iso_time(object.get("updatedAt")?)?;

    // Node also checks deferredWork, toolNonExecutionKind, toolSurface, toolIcon and toolSource;
    // the shell never shows them.
    let item_type = object.get("type")?.as_str()?.to_owned();
    let detail = match item_type.as_str() {
        "error" => ShellTurnItemDetail::Error {
            failure: decode_failure(object.get("failure")?)?,
        },
        "secret_request" => {
            decode_secret_request_fields(object)?;
            ShellTurnItemDetail::SecretRequest
        }
        "link_request" => {
            decode_link_request_fields(object)?;
            ShellTurnItemDetail::LinkRequest
        }
        _ => return None,
    };

    Some(ShellTurnItem {
        id,
        thread_id,
        run_id,
        node_id,
        provider_thread_id,
        native_id,
        ordinal,
        status: status.to_owned(),
        title,
        started_at,
        updated_at,
        item_type,
        detail,
    })
}

/// `secretRequestAsPendingInput`. `None` unless the item is a secret or link card with a `node_id`.
/// Otherwise `{"id": item.id, "kind": "user_input", "createdAt": started_at or updated_at, "blocking": true, "userOnly": true}`.
pub fn secret_request_as_pending_input(item: &ShellTurnItem) -> Option<Value> {
    let is_card = matches!(
        item.detail,
        ShellTurnItemDetail::SecretRequest | ShellTurnItemDetail::LinkRequest
    );
    if !is_card || item.node_id.is_none() {
        return None;
    }
    let created_at = match item.started_at.as_deref() {
        Some(started_at) => started_at,
        None => item.updated_at.as_str(),
    };
    Some(serde_json::json!({
        "id": &item.id,
        "kind": "user_input",
        "createdAt": created_at,
        "blocking": true,
        "userOnly": true,
    }))
}

/// `linkCardStillAsks`: true when `latest_user_authored_message_at` is `None`,
/// or is not later than the card's `started_at` (or `updated_at` when `started_at` is `None`).
pub fn link_card_still_asks(
    item: &ShellTurnItem,
    latest_user_authored_message_at: Option<&str>,
) -> bool {
    let Some(latest) = latest_user_authored_message_at else {
        return true;
    };
    let card_time = match item.started_at.as_deref() {
        Some(started_at) => started_at,
        None => item.updated_at.as_str(),
    };
    match (iso_millis(latest), iso_millis(card_time)) {
        (Some(latest_ms), Some(card_ms)) => latest_ms <= card_ms,
        _ => true,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn merge(base: &mut Value, extra: Value) {
        if let (Some(target), Some(source)) = (base.as_object_mut(), extra.as_object()) {
            for (key, value) in source {
                target.insert(key.clone(), value.clone());
            }
        }
    }

    fn base() -> Value {
        json!({
            "id": "i1",
            "threadId": "t1",
            "runId": "r1",
            "nodeId": "n1",
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": 3,
            "status": "failed",
            "title": null,
            "startedAt": null,
            "completedAt": null,
            "updatedAt": "2026-01-01T00:10:00.000Z",
        })
    }

    fn with(extra: Value) -> Value {
        let mut payload = base();
        merge(&mut payload, extra);
        payload
    }

    fn decode(payload: &Value) -> Option<ShellTurnItem> {
        decode_shell_turn_item(&payload.to_string())
    }

    fn payload1() -> Value {
        with(json!({
            "type": "error",
            "failure": {
                "class": "usage_limit",
                "message": " You hit the limit ",
                "code": "rate_limit",
                "retryable": false,
                "resetAt": "2026-01-02T00:00:00Z",
            },
        }))
    }

    #[test]
    fn decodes_the_common_fields_and_an_error_failure() {
        assert_eq!(
            decode(&payload1()),
            Some(ShellTurnItem {
                id: "i1".to_owned(),
                thread_id: "t1".to_owned(),
                run_id: Some("r1".to_owned()),
                node_id: Some("n1".to_owned()),
                provider_thread_id: None,
                native_id: None,
                ordinal: 3,
                status: "failed".to_owned(),
                title: None,
                started_at: None,
                updated_at: "2026-01-01T00:10:00.000Z".to_owned(),
                item_type: "error".to_owned(),
                detail: ShellTurnItemDetail::Error {
                    failure: ProviderFailure {
                        class: "usage_limit".to_owned(),
                        message: "You hit the limit".to_owned(),
                        code: Some("rate_limit".to_owned()),
                        retryable: Some(false),
                        reset_at: Some("2026-01-02T00:00:00Z".to_owned()),
                    },
                },
            })
        );
    }

    #[test]
    fn decodes_native_ref_title_started_at_and_retry() {
        let payload = with(json!({
            "nativeItemRef": {
                "driver": "codex",
                "nativeId": " n-1 ",
                "strength": "strong",
                "ordinal": 0,
            },
            "title": " Err ",
            "startedAt": "2026-01-01T00:09:00Z",
            "type": "error",
            "failure": {
                "class": "provider_error",
                "message": "boom",
                "code": null,
                "retryable": null,
            },
            "retry": {"attempt": 2, "maxAttempts": null, "retryDelayMs": 1500},
        }));
        let item = decode(&payload).expect("valid item");
        assert_eq!(item.native_id, Some("n-1".to_owned()));
        assert_eq!(item.title, Some(" Err ".to_owned()));
        assert_eq!(item.started_at, Some("2026-01-01T00:09:00.000Z".to_owned()));
        assert_eq!(
            item.detail,
            ShellTurnItemDetail::Error {
                failure: ProviderFailure {
                    class: "provider_error".to_owned(),
                    message: "boom".to_owned(),
                    code: None,
                    retryable: None,
                    reset_at: None,
                },
            }
        );
    }

    #[test]
    fn rejects_invalid_fields() {
        let mut bad_class = payload1();
        bad_class["failure"]["class"] = json!("quota");
        assert_eq!(decode(&bad_class), None);

        let mut long_message = payload1();
        long_message["failure"]["message"] = json!("a".repeat(4097));
        assert_eq!(decode(&long_message), None);

        let mut negative_ordinal = payload1();
        negative_ordinal["ordinal"] = json!(-1);
        assert_eq!(decode(&negative_ordinal), None);

        let mut bad_status = payload1();
        bad_status["status"] = json!("done");
        assert_eq!(decode(&bad_status), None);

        let mut medium_strength = payload1();
        medium_strength["nativeItemRef"] = json!({
            "driver": "codex",
            "nativeId": null,
            "strength": "medium",
        });
        assert_eq!(decode(&medium_strength), None);

        let mut bad_updated = payload1();
        bad_updated["updatedAt"] = json!("bad");
        assert_eq!(decode(&bad_updated), None);
    }

    #[test]
    fn ignores_unhandled_types() {
        let payload = with(json!({"type": "assistant_message"}));
        assert_eq!(decode(&payload), None);
    }

    fn waiting(extra: Value) -> Value {
        let mut payload = with(json!({"status": "waiting"}));
        merge(&mut payload, extra);
        payload
    }

    fn secret_request_payload() -> Value {
        waiting(json!({
            "startedAt": "2026-01-01T00:05:00Z",
            "type": "secret_request",
            "label": " API key ",
            "reason": "needed",
            "secretStatus": "pending",
        }))
    }

    #[test]
    fn decodes_secret_request_and_builds_pending_input() {
        let item = decode(&secret_request_payload()).expect("valid secret request");
        assert_eq!(item.item_type, "secret_request");
        assert_eq!(item.started_at.as_deref(), Some("2026-01-01T00:05:00.000Z"));
        assert_eq!(item.detail, ShellTurnItemDetail::SecretRequest);
        assert_eq!(
            secret_request_as_pending_input(&item),
            Some(json!({
                "id": "i1",
                "kind": "user_input",
                "createdAt": "2026-01-01T00:05:00.000Z",
                "blocking": true,
                "userOnly": true,
            }))
        );
    }

    #[test]
    fn rejects_invalid_secret_and_link_cards() {
        assert_eq!(
            decode(&waiting(json!({
                "type": "secret_request",
                "label": "k",
                "reason": "r",
                "secretStatus": "stored",
            }))),
            None
        );
        assert_eq!(
            decode(&waiting(json!({
                "type": "link_request",
                "reason": "r",
                "linkStatus": "pending",
                "url": " ",
            }))),
            None
        );
    }

    #[test]
    fn decodes_link_request_and_builds_pending_input_from_updated_at() {
        let item = decode(&waiting(json!({
            "type": "link_request",
            "reason": "link vps",
            "linkStatus": "pending",
            "hint": "vps",
            "requestedAccess": "auto",
        })))
        .expect("valid link request");
        assert_eq!(item.detail, ShellTurnItemDetail::LinkRequest);
        assert_eq!(
            secret_request_as_pending_input(&item),
            Some(json!({
                "id": "i1",
                "kind": "user_input",
                "createdAt": "2026-01-01T00:10:00.000Z",
                "blocking": true,
                "userOnly": true,
            }))
        );
    }

    #[test]
    fn pending_input_needs_a_node_and_a_card() {
        let mut without_node = secret_request_payload();
        without_node["nodeId"] = Value::Null;
        let item = decode(&without_node).expect("valid card without node");
        assert_eq!(secret_request_as_pending_input(&item), None);
        let error_item = decode(&payload1()).expect("valid error");
        assert_eq!(secret_request_as_pending_input(&error_item), None);
    }

    #[test]
    fn link_card_still_asks_until_the_user_writes_after_it() {
        let card = |started_at: Option<&str>| ShellTurnItem {
            id: "i1".to_owned(),
            thread_id: "t1".to_owned(),
            run_id: None,
            node_id: Some("n1".to_owned()),
            provider_thread_id: None,
            native_id: None,
            ordinal: 0,
            status: "waiting".to_owned(),
            title: None,
            started_at: started_at.map(str::to_owned),
            updated_at: "2026-01-01T02:00:00.000Z".to_owned(),
            item_type: "link_request".to_owned(),
            detail: ShellTurnItemDetail::LinkRequest,
        };
        assert!(link_card_still_asks(&card(None), None));
        assert!(link_card_still_asks(
            &card(None),
            Some("2026-01-01T01:00:00.000Z")
        ));
        assert!(link_card_still_asks(
            &card(None),
            Some("2026-01-01T02:00:00.000Z")
        ));
        assert!(!link_card_still_asks(
            &card(None),
            Some("2026-01-01T02:00:00.001Z")
        ));
        assert!(!link_card_still_asks(
            &card(Some("2026-01-01T01:30:00.000Z")),
            Some("2026-01-01T01:45:00.000Z")
        ));
    }
}
