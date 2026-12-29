//! Whose an `/mcp` request is. Node holds the credentials, so it decides
//! (apps/server/src/ortresd/OrtresdMcpCallers.ts).

use std::net::IpAddr;
use std::time::Duration;

use axum::http::{HeaderMap, Method};
use serde_json::{Map, Value, json};

use super::mcp_invocation_context::McpInvocationScope;
use crate::net::{SIDECAR_HEADER, upstream_headers};
use crate::node_calls::NodeCalls;

const CALLER: &str = "mcpCaller";
const TIMEOUT: Duration = Duration::from_secs(10);

/// The headers as Node reads them from a forwarded request: repeats are joined.
fn forwarded(headers: &HeaderMap, peer: IpAddr) -> Option<Map<String, Value>> {
    let mut headers = upstream_headers(headers, peer, "", false);
    headers.remove(SIDECAR_HEADER);
    headers
        .keys()
        .map(|name| {
            let values = headers.get_all(name).iter().map(|value| value.to_str());
            let values = values.collect::<Result<Vec<_>, _>>().ok()?;
            Some((name.as_str().to_owned(), Value::from(values.join(", "))))
        })
        .collect()
}

/// `None` leaves the request to Node, which also words every refusal.
pub async fn ask(
    node: &NodeCalls,
    method: &Method,
    headers: &HeaderMap,
    peer: IpAddr,
) -> Option<McpInvocationScope> {
    let headers = forwarded(headers, peer)?;
    let payload = json!({ "method": method.as_str(), "headers": headers });
    // Without what went wrong: that can quote the request or the scope.
    let Ok(answer) = node.call(CALLER, payload, TIMEOUT).await else {
        tracing::warn!("Node did not say whose an MCP request is, so it answers that itself");
        return None;
    };
    serde_json::from_value(answer).unwrap_or_else(|_| {
        tracing::warn!("Node named a caller of /mcp in a way ortresd does not know");
        None
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::net::Ipv4Addr;
    use std::sync::Arc;

    use futures::StreamExt as _;
    use ortres_protocol::message::Exit;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::managed_settings::RuntimeMode;
    use crate::mcp::mcp_invocation_context::{ClientModes, McpCapability, ProviderInteractionMode};

    /// What Node was asked, and whom it named.
    async fn asked(answer: Value) -> (Value, Option<McpInvocationScope>) {
        let node = Arc::<NodeCalls>::default();
        let mut requests = node.subscribe();
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("authorization", "Bearer token"),
            ("t3-mode-limit", "auto/default"),
            ("accept", "application/json"),
            ("accept", "text/event-stream"),
            ("x-forwarded-for", "10.0.0.1"),
            (SIDECAR_HEADER, "guess"),
        ] {
            headers.append(name, value.parse().unwrap());
        }
        let peer = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 7));
        let (scope, payload) = tokio::join!(ask(&node, &Method::POST, &headers, peer), async {
            let request = requests.next().await.unwrap().unwrap().remove(0);
            assert_eq!(request["tag"], json!(CALLER));
            node.answer(request["id"].as_u64().unwrap(), Exit::Success(answer));
            request["payload"].clone()
        });
        (payload, scope)
    }

    /// The peer of `OrtresdMcpCallers.test.ts`.
    fn peer() -> Value {
        json!({
            "environmentId": "environment-1",
            "capabilities": ["orchestration", "team-member"],
            "issuedAt": 6,
            "requestNamespace": "client:session-2",
            "client": {
                "sessionId": "session-2",
                "label": "Other Mac",
                "access": "auto",
                "linked": true,
                "linkExpiresAt": 4_102_444_800_000_i64,
                "narrowedTo": { "runtimeMode": "approval-required", "interactionMode": "plan" },
            },
            "runtimeModeCeiling": "auto",
        })
    }

    #[tokio::test]
    async fn asks_node_whose_a_request_is() {
        let (payload, scope) = asked(peer()).await;
        assert_eq!(
            payload,
            json!({
                "method": "POST",
                "headers": {
                    "authorization": "Bearer token",
                    "t3-mode-limit": "auto/default",
                    "accept": "application/json, text/event-stream",
                    "x-forwarded-for": "192.168.1.7",
                },
            })
        );
        let scope = scope.unwrap();
        assert!(scope.capabilities.contains(&McpCapability::TeamMember));
        assert_eq!(scope.runtime_mode_ceiling, Some(RuntimeMode::Auto));
        assert!(scope.thread.is_none() && !scope.workflows);
        let client = scope.client.unwrap();
        assert!(client.linked);
        assert_eq!(client.link_expires_at, Some(4_102_444_800_000));
        let narrowed = ClientModes {
            runtime_mode: RuntimeMode::ApprovalRequired,
            interaction_mode: ProviderInteractionMode::Plan,
        };
        assert_eq!(client.narrowed_to, Some(narrowed));
    }

    #[tokio::test]
    async fn a_scope_that_is_not_understood_is_no_scope() {
        assert_eq!(asked(Value::Null).await.1, None);
        for (path, value) in [
            ("/narrowerThanBefore", json!(true)),
            ("/client/readOnlyToday", json!(true)),
            ("/client/access", json!("some")),
            ("/client/narrowedTo/runtimeMode", json!("some")),
            ("/capabilities", json!(["everything"])),
            ("/runtimeModeCeiling", json!("some")),
        ] {
            let mut unknown = peer();
            let (parent, key) = path.rsplit_once('/').unwrap();
            unknown.pointer_mut(parent).unwrap()[key] = value;
            assert_eq!(asked(unknown).await.1, None, "{path}");
        }
        let unconnected = NodeCalls::default();
        let peer = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let none = ask(&unconnected, &Method::POST, &HeaderMap::new(), peer).await;
        assert_eq!(none, None);
    }
}
