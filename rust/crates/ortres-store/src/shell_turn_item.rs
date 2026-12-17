use serde_json::Value;

use crate::payload_scalars::{
    iso_time, non_negative_int, positive_int, provider_slug, trimmed_non_empty,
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
    // O27 (#1265) adds `SecretRequest` and `LinkRequest`; O28 (#1266) adds the work variants.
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
}
