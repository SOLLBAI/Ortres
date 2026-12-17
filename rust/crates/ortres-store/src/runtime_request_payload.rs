use crate::payload_scalars::{iso_time, non_negative_int, provider_slug, trimmed_non_empty};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellRuntimeRequest {
    pub id: String,
    pub kind: String,
    pub created_at: String,
    pub response_capability: String,
}

pub fn decode_shell_runtime_request(payload_json: &str) -> Option<ShellRuntimeRequest> {
    let v: Value = serde_json::from_str(payload_json).ok()?;
    let obj = v.as_object()?;
    let id = trimmed_non_empty(obj.get("id")?)?;
    let node_id = trimmed_non_empty(obj.get("nodeId")?)?;
    // providerTurnId null or id
    let pt = obj.get("providerTurnId")?;
    if !pt.is_null() {
        trimmed_non_empty(pt)?;
    }

    // nativeRequestRef key required
    let native_ref = obj.get("nativeRequestRef")?;
    if !native_ref.is_null() {
        let nobj = native_ref.as_object()?;
        let driver = trimmed_non_empty(nobj.get("driver")?)?;
        provider_slug(&Value::String(driver))?;
        let nid = nobj.get("nativeId")?;
        if !nid.is_null() {
            trimmed_non_empty(nid)?;
        }
        let strength = nobj.get("strength")?.as_str()?;
        if !matches!(strength, "strong" | "weak" | "none") {
            return None;
        }
        if let Some(fp) = nobj.get("fingerprint") {
            trimmed_non_empty(fp)?;
        }
        if let Some(ord) = nobj.get("ordinal") {
            non_negative_int(ord)?;
        }
    }

    // kind
    let kind = obj.get("kind")?.as_str()?;
    let valid_kinds = [
        "command",
        "file-read",
        "file-change",
        "mcp-elicitation",
        "permission",
        "dynamic_tool_call",
        "user_input",
        "auth_refresh",
    ];
    if !valid_kinds.contains(&kind) {
        return None;
    }

    // status
    let status = obj.get("status")?.as_str()?;
    if !matches!(status, "pending" | "resolved" | "expired" | "cancelled") {
        return None;
    }

    // responseCapability
    let rc = obj.get("responseCapability")?.as_object()?;
    let rtype = rc.get("type")?.as_str()?;
    let response_capability = match rtype {
        "live" => {
            trimmed_non_empty(rc.get("providerSessionId")?)?;
            if let Some(sf) = rc.get("supportsFeedback")
                && !sf.is_boolean()
            {
                return None;
            }
            "live".to_owned()
        }
        "message" => "message".to_owned(),
        "not_resumable" => {
            rc.get("reason")?.as_str()?;
            "not_resumable".to_owned()
        }
        _ => return None,
    };

    // createdAt iso_time
    let created_at_raw = obj.get("createdAt")?.as_str()?;
    let created_at = iso_time(&Value::String(created_at_raw.to_owned()))?;

    // resolvedAt null or iso_time
    let resolved_at = obj.get("resolvedAt")?;
    if !resolved_at.is_null() {
        let s = resolved_at.as_str()?;
        iso_time(&Value::String(s.to_owned()))?;
    }

    // decision, feedback and answers are not checked here because the shell never shows them.

    // Use fields id, kind, created_at, response_capability
    let _ = node_id; // used only for validation
    Some(ShellRuntimeRequest {
        id,
        kind: kind.to_owned(),
        created_at,
        response_capability,
    })
}

pub fn pending_runtime_request_summary(request: &ShellRuntimeRequest) -> Value {
    let mut map = Map::new();
    map.insert("id".to_owned(), Value::String(request.id.clone()));
    map.insert("kind".to_owned(), Value::String(request.kind.clone()));
    map.insert(
        "createdAt".to_owned(),
        Value::String(request.created_at.clone()),
    );
    map.insert(
        "blocking".to_owned(),
        Value::Bool(request.response_capability != "message"),
    );
    Value::Object(map)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn base() -> String {
        r#"{"id":"rq1","nodeId":"n1","providerTurnId":null,"nativeRequestRef":null,"kind":"command","status":"pending","responseCapability":{"type":"live","providerSessionId":"ps1"},"createdAt":"2026-01-01T00:03:00Z","resolvedAt":null}"#.to_owned()
    }

    #[test]
    fn accepts_every_provider_request_kind() {
        for kind in ["permission", "file-read", "file-change", "mcp-elicitation"] {
            let payload = base().replace("\"kind\":\"command\"", &format!("\"kind\":\"{kind}\""));
            let request = decode_shell_runtime_request(&payload).unwrap();
            assert_eq!(request.kind, kind);
        }
    }

    #[test]
    fn cases() {
        let req = decode_shell_runtime_request(&base()).unwrap();
        assert_eq!(req.id, "rq1");
        assert_eq!(req.kind, "command");
        assert_eq!(req.created_at, "2026-01-01T00:03:00.000Z");
        assert_eq!(req.response_capability, "live");
        assert_eq!(
            serde_json::to_string(&pending_runtime_request_summary(&req)).unwrap(),
            r#"{"id":"rq1","kind":"command","createdAt":"2026-01-01T00:03:00.000Z","blocking":true}"#
        );

        let mut v = base();
        v = v.replace("\"kind\":\"command\"", "\"kind\":\"user_input\"");
        v = v.replace(
            r#""responseCapability":{"type":"live","providerSessionId":"ps1"}"#,
            r#""responseCapability":{"type":"message"}"#,
        );
        let req = decode_shell_runtime_request(&v).unwrap();
        assert_eq!(
            serde_json::to_string(&pending_runtime_request_summary(&req)).unwrap(),
            r#"{"id":"rq1","kind":"user_input","createdAt":"2026-01-01T00:03:00.000Z","blocking":false}"#
        );

        let json_str = r#"{"id":"rq1","nodeId":"n1","providerTurnId":null,"nativeRequestRef":null,"kind":"auth_refresh","status":"resolved","responseCapability":{"type":"not_resumable","reason":"gone"},"createdAt":"2026-01-01T00:03:00Z","resolvedAt":"2026-01-01T00:04:00Z"}"#;
        let req = decode_shell_runtime_request(json_str).unwrap();
        assert_eq!(
            serde_json::to_string(&pending_runtime_request_summary(&req)).unwrap(),
            r#"{"id":"rq1","kind":"auth_refresh","createdAt":"2026-01-01T00:03:00.000Z","blocking":true}"#
        );

        assert_eq!(
            decode_shell_runtime_request(
                &base().replace("\"kind\":\"command\"", "\"kind\":\"telepathy\"")
            ),
            None
        );
        assert_eq!(
            decode_shell_runtime_request(
                &base().replace("\"status\":\"pending\"", "\"status\":\"open\"")
            ),
            None
        );
        assert_eq!(
            decode_shell_runtime_request(&base().replace(
                r#""responseCapability":{"type":"live","providerSessionId":"ps1"}"#,
                r#""responseCapability":{"type":"live"}"#
            )),
            None
        );
        assert_eq!(
            decode_shell_runtime_request(&base().replace(
                r#""responseCapability":{"type":"live","providerSessionId":"ps1"}"#,
                r#""responseCapability":{"type":"other"}"#
            )),
            None
        );
        assert_eq!(
            decode_shell_runtime_request(&base().replace("2026-01-01T00:03:00Z", "x")),
            None
        );
    }
}
