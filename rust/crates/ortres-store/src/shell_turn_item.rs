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
    Error {
        failure: ProviderFailure,
    },
    SecretRequest,
    LinkRequest,
    Command {
        input: String,
        monitor: bool,
    },
    DynamicTool {
        tool_name: Option<String>,
        input: Value,
    },
    Subagent {
        origin: String,
        child_thread_id: Option<String>,
        prompt: String,
    },
    FileChange,
    FileSearch,
    WebSearch,
    Compaction,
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

pub(crate) fn decode_failure(value: &Value) -> Option<ProviderFailure> {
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

fn is_safe_int_any(value: &Value) -> Option<i64> {
    let n = match value {
        Value::Number(num) => {
            if let Some(i) = num.as_i64() {
                i as f64
            } else {
                num.as_f64()?
            }
        }
        _ => return None,
    };
    if !n.is_finite() || n.fract() != 0.0 {
        return None;
    }
    const MAX_SAFE: f64 = 9007199254740991.0;
    if n.abs() > MAX_SAFE {
        return None;
    }
    Some(n as i64)
}

fn decode_command_fields(object: &Map<String, Value>) -> Option<ShellTurnItemDetail> {
    let input = object.get("input")?.as_str()?.to_owned();
    // output, outputOmitted, outputIndicatesFailure are not checked (shell doesn't show)
    // but validate types lightly as Node does.
    if let Some(output) = object.get("output")
        && !output.is_string()
    {
        return None;
    }
    if let Some(v) = object.get("outputOmitted")
        && !v.is_boolean()
    {
        return None;
    }
    if let Some(v) = object.get("outputIndicatesFailure")
        && !v.is_boolean()
    {
        return None;
    }
    if let Some(exit_code) = object.get("exitCode") {
        is_safe_int_any(exit_code)?;
    }
    if let Some(cw) = object.get("completionWake")
        && cw.as_str()? != "always"
    {
        return None;
    }
    let monitor = match object.get("monitor") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return None,
    };
    Some(ShellTurnItemDetail::Command { input, monitor })
}

fn decode_dynamic_tool_fields(object: &Map<String, Value>) -> Option<ShellTurnItemDetail> {
    // toolName is required key, null or id
    let tool_name = match object.get("toolName")? {
        Value::Null => None,
        other => Some(trimmed_non_empty(other)?),
    };
    if let Some(vp) = object.get("viewedImagePath") {
        trimmed_non_empty(vp)?;
    }
    let input = object.get("input")?.clone();
    // output is any value, outputOmitted opt boolean – not checked beyond type
    if let Some(v) = object.get("outputOmitted")
        && !v.is_boolean()
    {
        return None;
    }
    Some(ShellTurnItemDetail::DynamicTool { tool_name, input })
}

fn decode_subagent_fields(object: &Map<String, Value>) -> Option<ShellTurnItemDetail> {
    trimmed_non_empty(object.get("subagentId")?)?;
    let origin = object.get("origin")?.as_str()?;
    if !matches!(origin, "provider_native" | "app_owned") {
        return None;
    }
    provider_slug(object.get("driver")?)?;
    provider_slug(object.get("providerInstanceId")?)?;
    let child_thread_id = match object.get("childThreadId")? {
        Value::Null => None,
        other => Some(trimmed_non_empty(other)?),
    };
    let prompt = object.get("prompt")?.as_str()?.to_owned();
    if let Some(p) = object.get("progress") {
        p.as_str()?;
    }
    match object.get("result")? {
        Value::Null => {}
        Value::String(_) => {}
        _ => return None,
    }
    if let Some(v) = object.get("promptOmitted")
        && v.as_bool() != Some(true)
    {
        return None;
    }
    if let Some(v) = object.get("resultOmitted")
        && v.as_bool() != Some(true)
    {
        return None;
    }
    // remoteChild not checked
    Some(ShellTurnItemDetail::Subagent {
        origin: origin.to_owned(),
        child_thread_id,
        prompt,
    })
}

fn decode_file_change_fields(object: &Map<String, Value>) -> Option<ShellTurnItemDetail> {
    trimmed_non_empty(object.get("fileName")?)?;
    if let Some(v) = object.get("additions") {
        non_negative_int(v)?;
    }
    if let Some(v) = object.get("deletions") {
        non_negative_int(v)?;
    }
    if let Some(v) = object.get("diffStr")
        && !v.is_string()
    {
        return None;
    }
    if let Some(v) = object.get("oldStr")
        && !v.is_string()
    {
        return None;
    }
    if let Some(v) = object.get("newStr")
        && !v.is_string()
    {
        return None;
    }
    // changes not checked – Node checks it, shell never shows; accept few payloads Node rejects
    Some(ShellTurnItemDetail::FileChange)
}

fn decode_file_search_fields(object: &Map<String, Value>) -> Option<ShellTurnItemDetail> {
    if let Some(v) = object.get("pattern")
        && !v.is_string()
    {
        return None;
    }
    // results not checked
    Some(ShellTurnItemDetail::FileSearch)
}

fn decode_web_search_fields(object: &Map<String, Value>) -> Option<ShellTurnItemDetail> {
    if let Some(v) = object.get("patterns") {
        let arr = v.as_array()?;
        for item in arr {
            item.as_str()?;
        }
    }
    // results not checked
    Some(ShellTurnItemDetail::WebSearch)
}

fn decode_compaction_fields(object: &Map<String, Value>) -> Option<ShellTurnItemDetail> {
    match object.get("driver")? {
        Value::Null => {}
        other => {
            provider_slug(other)?;
        }
    }
    if let Some(v) = object.get("summary")
        && !v.is_string()
    {
        return None;
    }
    if let Some(v) = object.get("beforeTokenCount") {
        non_negative_int(v)?;
    }
    if let Some(v) = object.get("afterTokenCount") {
        non_negative_int(v)?;
    }
    Some(ShellTurnItemDetail::Compaction)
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
    // O28: changes, results, remoteChild etc are not checked – shell never shows them; we accept
    // a few payloads Node rejects (see decode_* helpers).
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
        "command_execution" => decode_command_fields(object)?,
        "dynamic_tool" => decode_dynamic_tool_fields(object)?,
        "subagent" => decode_subagent_fields(object)?,
        "file_change" => decode_file_change_fields(object)?,
        "file_search" => decode_file_search_fields(object)?,
        "web_search" => decode_web_search_fields(object)?,
        "compaction" => decode_compaction_fields(object)?,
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

    fn running(extra: Value) -> Value {
        let mut payload = with(json!({"status": "running"}));
        merge(&mut payload, extra);
        payload
    }

    #[test]
    fn o28_command_execution() {
        let item = decode(&running(json!({
            "type": "command_execution",
            "input": "vp dev",
            "monitor": true
        })))
        .expect("command_execution valid");
        assert_eq!(
            item.detail,
            ShellTurnItemDetail::Command {
                input: "vp dev".to_owned(),
                monitor: true
            }
        );

        // absent monitor defaults to false
        let absent = decode(&running(json!({
            "type": "command_execution",
            "input": "vp dev"
        })))
        .expect("monitor absent");
        assert_eq!(
            absent.detail,
            ShellTurnItemDetail::Command {
                input: "vp dev".to_owned(),
                monitor: false
            }
        );

        // monitor false valid
        let false_mon = decode(&running(json!({
            "type": "command_execution",
            "input": "vp dev",
            "monitor": false
        })))
        .expect("monitor false");
        assert_eq!(
            false_mon.detail,
            ShellTurnItemDetail::Command {
                input: "vp dev".to_owned(),
                monitor: false
            }
        );

        assert_eq!(
            decode(&running(json!({"type": "command_execution", "input": 5}))),
            None
        );
        assert_eq!(
            decode(&running(json!({
                "type": "command_execution",
                "input": " ls ",
                "exitCode": 1.5
            }))),
            None
        );
        assert_eq!(
            decode(&running(json!({
                "type": "command_execution",
                "input": " ls ",
                "completionWake": "never"
            }))),
            None
        );
        // non-boolean monitor must be rejected
        assert_eq!(
            decode(&running(json!({
                "type": "command_execution",
                "input": "vp dev",
                "monitor": "true"
            }))),
            None
        );
        assert_eq!(
            decode(&running(json!({
                "type": "command_execution",
                "input": "vp dev",
                "monitor": null
            }))),
            None
        );
        assert_eq!(
            decode(&running(json!({
                "type": "command_execution",
                "input": "vp dev",
                "monitor": 1
            }))),
            None
        );
    }

    #[test]
    fn o28_dynamic_tool() {
        let item = decode(&running(json!({
            "type": "dynamic_tool",
            "toolName": " mcp__t3__t3_thread_wait ",
            "input": {"threadId": "t9"}
        })))
        .expect("dynamic_tool valid");
        assert_eq!(
            item.detail,
            ShellTurnItemDetail::DynamicTool {
                tool_name: Some("mcp__t3__t3_thread_wait".to_owned()),
                input: json!({"threadId": "t9"})
            }
        );

        let item2 = decode(&running(json!({
            "type": "dynamic_tool",
            "toolName": null,
            "input": null,
            "output": {"a": 1}
        })))
        .expect("dynamic_tool null");
        assert_eq!(
            item2.detail,
            ShellTurnItemDetail::DynamicTool {
                tool_name: None,
                input: Value::Null
            }
        );

        assert_eq!(
            decode(&running(json!({"type": "dynamic_tool", "toolName": "x"}))),
            None
        );
        assert_eq!(
            decode(&running(
                json!({"type": "dynamic_tool", "toolName": " ", "input": 1})
            )),
            None
        );
    }

    #[test]
    fn o28_subagent() {
        let item = decode(&running(json!({
            "type": "subagent",
            "subagentId": "sa1",
            "origin": "provider_native",
            "driver": "claudeAgent",
            "providerInstanceId": "claudeAgent",
            "childThreadId": null,
            "prompt": " Review the diff ",
            "result": null
        })))
        .expect("subagent valid");
        assert_eq!(
            item.detail,
            ShellTurnItemDetail::Subagent {
                origin: "provider_native".to_owned(),
                child_thread_id: None,
                prompt: " Review the diff ".to_owned()
            }
        );

        assert_eq!(
            decode(&running(json!({
                "type": "subagent",
                "subagentId": "sa1",
                "origin": "remote",
                "driver": "claudeAgent",
                "providerInstanceId": "claudeAgent",
                "childThreadId": null,
                "prompt": " Review the diff ",
                "result": null
            }))),
            None
        );

        let item2 = decode(&running(json!({
            "type": "subagent",
            "subagentId": "sa1",
            "origin": "app_owned",
            "driver": "claudeAgent",
            "providerInstanceId": "claudeAgent",
            "childThreadId": " c1 ",
            "prompt": " Review the diff ",
            "result": null
        })))
        .expect("subagent with child");
        assert_eq!(
            item2.detail,
            ShellTurnItemDetail::Subagent {
                origin: "app_owned".to_owned(),
                child_thread_id: Some("c1".to_owned()),
                prompt: " Review the diff ".to_owned()
            }
        );

        assert_eq!(
            decode(&running(json!({
                "type": "subagent",
                "subagentId": "sa1",
                "origin": "provider_native",
                "driver": "claudeAgent",
                "providerInstanceId": "claudeAgent",
                "childThreadId": null,
                "prompt": " Review the diff "
            }))),
            None
        );
    }

    #[test]
    fn o28_compaction_web_file_search() {
        let comp = decode(&running(json!({"type": "compaction", "driver": null})))
            .expect("compaction null driver");
        assert_eq!(comp.detail, ShellTurnItemDetail::Compaction);

        assert_eq!(decode(&running(json!({"type": "compaction"}))), None);

        let ws = decode(&running(json!({"type": "web_search"}))).expect("web_search");
        assert_eq!(ws.detail, ShellTurnItemDetail::WebSearch);

        let fs = decode(&running(json!({"type": "file_search"}))).expect("file_search");
        assert_eq!(fs.detail, ShellTurnItemDetail::FileSearch);
    }

    #[test]
    fn o28_file_change() {
        assert_eq!(decode(&running(json!({"type": "file_change"}))), None);
        let fc = decode(&running(json!({
            "type": "file_change",
            "fileName": " a.ts ",
            "additions": 2
        })))
        .expect("file_change valid");
        assert_eq!(fc.detail, ShellTurnItemDetail::FileChange);
    }
}
