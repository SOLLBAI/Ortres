//! RPC methods ortresd answers itself. Everything else goes to the Node server.

use crate::list_entries;
use futures::FutureExt;
use ortres_protocol::{Failure, RequestId, Router, Session};
use serde_json::{Value, json};
use std::sync::Arc;

const LIST_ENTRIES: &str = "projects.listEntries";

/// Whether this client message is handled here. A request is taken only when
/// its payload is one Rust answers exactly like Node; anything unusual,
/// invalid payloads included, goes to Node for Node's own answer.
pub fn is_local(message: &Value, session: &Session) -> bool {
    match message.get("_tag").and_then(Value::as_str) {
        Some("Request") => {
            message.get("isNotification") != Some(&Value::Bool(true))
                && message.get("tag").and_then(Value::as_str) == Some(LIST_ENTRIES)
                && message.get("payload").is_some_and(is_ported_list_entries)
        }
        Some("Ack" | "Interrupt") => message
            .get("requestId")
            .and_then(RequestId::from_value)
            .is_some_and(|id| session.owns(&id)),
        _ => false,
    }
}

/// The file-tree form (`directoryPath` given). Without it Node answers from
/// its fuzzy search index, which is not ported.
fn is_ported_list_entries(payload: &Value) -> bool {
    let trimmed = |key: &str, allow_empty: bool| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|text| text.trim() == text && (allow_empty || !text.is_empty()))
    };
    trimmed("cwd", false) && trimmed("directoryPath", true)
}

/// Methods for one connection, authorized with that session's scopes.
pub fn router(scopes: Vec<String>) -> Router {
    let scopes = Arc::new(scopes);
    Router::new().unary(LIST_ENTRIES, move |payload, _| {
        let scopes = scopes.clone();
        async move {
            require_scope(&scopes, "filesystem:read")?;
            let cwd = payload["cwd"].as_str().unwrap_or_default().to_string();
            let directory_path = payload["directoryPath"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            match tokio::task::spawn_blocking(move || list_entries::list(&cwd, &directory_path))
                .await
            {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(error)) => Err(Failure::Fail(error)),
                Err(join) => Err(Failure::Die(json!(join.to_string()))),
            }
        }
        .boxed()
    })
}

/// `rpcAuthorizationError` in apps/server/src/auth/RpcAuthorization.ts.
fn require_scope(scopes: &[String], scope: &str) -> Result<(), Failure> {
    if scopes.iter().any(|granted| granted == scope) {
        return Ok(());
    }
    Err(Failure::Fail(json!({
        "_tag": "EnvironmentAuthorizationError",
        "message": format!("The authenticated token is missing required scope: {scope}."),
        "requiredScope": legacy_parent(scope),
        "requiredPermission": scope,
    })))
}

/// `authScopeRequiredResponse` in packages/contracts/src/auth.ts, so older
/// clients can still decode the scope.
fn legacy_parent(scope: &str) -> &str {
    match scope {
        "filesystem:read" | "diagnostics:read" => "orchestration:read",
        "settings:write"
        | "providers:manage"
        | "environment:maintain"
        | "preview:operate"
        | "source-control:write"
        | "filesystem:write" => "orchestration:operate",
        "terminal:read" => "terminal:operate",
        "relay:configure" => "relay:write",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_the_file_tree_form() {
        let session = Session::new(Arc::new(Router::new()), Vec::new());
        let request = |payload: Value| json!({ "_tag": "Request", "id": "1", "tag": LIST_ENTRIES, "payload": payload, "headers": [] });
        assert!(is_local(
            &request(json!({ "cwd": "C:/p", "directoryPath": "" })),
            &session
        ));
        assert!(!is_local(&request(json!({ "cwd": "C:/p" })), &session));
        assert!(!is_local(
            &request(json!({ "cwd": " C:/p", "directoryPath": "" })),
            &session
        ));
        assert!(!is_local(
            &request(json!({ "cwd": "", "directoryPath": "" })),
            &session
        ));
        assert!(!is_local(&json!({ "_tag": "Ping" }), &session));
        assert!(!is_local(
            &json!({ "_tag": "Ack", "requestId": "1" }),
            &session
        ));
    }
}
