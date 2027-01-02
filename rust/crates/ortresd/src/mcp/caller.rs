//! Whose an `/mcp` request is. Node holds the credentials of the threads' agents, and unless
//! ortresd owns sign-in those of every client, so it decides
//! (apps/server/src/ortresd/OrtresdMcpCallers.ts).

use std::net::IpAddr;
use std::time::Duration;

use axum::body::Body;
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, Response, StatusCode, header};
use serde_json::{Map, Value, json};

use super::http_server::write;
use super::mcp_invocation_context::McpInvocationScope;
use super::mcp_invocation_context::with_runtime_mode_ceiling;
use crate::auth::environment_auth::bootstrap_exchange_result::parse_bearer_token;
use crate::auth::environment_auth::http_routes::McpRefusal;
use crate::auth::node_request::node_request;
use crate::auth::owner::Answering;
use crate::net::client_headers;
use crate::node_calls::NodeCalls;
use crate::proxy::status;

pub const CALLER: &str = "mcpCaller";
const TIMEOUT: Duration = Duration::from_secs(10);

pub enum Caller {
    /// Node says, for each request from this address.
    Asked(IpAddr),
    Known(Box<McpInvocationScope>),
}

impl Caller {
    /// `None` leaves the request to Node, which also words the refusal.
    pub async fn scope(&self, node: &NodeCalls, parts: &Parts) -> Option<McpInvocationScope> {
        let scope = match self {
            Self::Asked(peer) => ask(node, &parts.method, &parts.headers, *peer).await,
            Self::Known(scope) => Some((**scope).clone()),
        };
        scope
            .map(|scope| with_runtime_mode_ceiling(scope, crate::policy::managed_policy::ceiling()))
    }

    /// Settles the caller at once, so that the refusal is worded here.
    pub async fn without_node(
        self,
        node: &NodeCalls,
        parts: &Parts,
    ) -> Result<Self, Box<Response<Body>>> {
        let Self::Asked(peer) = self else {
            return Ok(self);
        };
        if let Some(scope) = self.scope(node, parts).await {
            return Ok(Self::Known(Box::new(scope)));
        }
        let request = node_request(parts, peer, false).ok();
        let presented = request.as_ref().and_then(parse_bearer_token).is_some();
        tracing::warn!(
            presented,
            "rejected MCP request with an unusable credential"
        );
        // No OAuth is offered to an agent: that would outlive its session.
        let challenge = if presented {
            r#"Bearer error="invalid_token""#
        } else {
            "Bearer"
        };
        let refusal = McpRefusal::Credential(challenge.to_owned());
        Err(Box::new(refused(refusal, &parts.headers).await))
    }
}

/// Checks a client's credential here when ortresd owns sign-in. The error is the refusal.
pub async fn identify(
    sign_in: &Answering,
    peer: IpAddr,
    parts: &Parts,
) -> Result<Caller, Box<Response<Body>>> {
    if matches!(sign_in, Answering::Node) {
        return Ok(Caller::Asked(peer));
    }
    let request =
        node_request(parts, peer, false).map_err(|_| Box::new(status(StatusCode::BAD_REQUEST)))?;
    // A session's token is `<payload>.<signature>`, and a thread's has no dot.
    if parse_bearer_token(&request).is_some_and(|token| !token.contains('.')) {
        return Ok(Caller::Asked(peer));
    }
    let Answering::Ortresd(routes) = sign_in else {
        return Err(Box::new(status(StatusCode::SERVICE_UNAVAILABLE)));
    };
    match routes.admit_mcp_client(&request).await {
        Ok(scope) => Ok(Caller::Known(Box::new(scope))),
        Err(refusal) => Err(Box::new(refused(refusal, &parts.headers).await)),
    }
}

/// As McpHttpServer.ts words it.
async fn refused(refusal: McpRefusal, asked: &HeaderMap) -> Response<Body> {
    let (code, error, message) = match &refusal {
        McpRefusal::Credential(_) => (
            StatusCode::UNAUTHORIZED,
            "invalid_mcp_credential",
            "A valid Ortres MCP credential is required.",
        ),
        McpRefusal::ModeLimit => (
            StatusCode::BAD_REQUEST,
            "invalid_mode_limit",
            "T3-Mode-Limit must be <runtimeMode>/<interactionMode>, e.g. auto/default.",
        ),
        McpRefusal::LinkedEnvironmentsOff => (
            StatusCode::FORBIDDEN,
            "linked_environments_off",
            "Linked environments is off on this machine. Turn it on in its Settings → Labs.",
        ),
    };
    let body = json!({ "error": error, "message": message }).to_string();
    let encoding = asked
        .get(header::ACCEPT_ENCODING)
        .and_then(|value| value.to_str().ok());
    let mut response = write(code, body.into_bytes(), false, encoding).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let McpRefusal::Credential(challenge) = refusal
        && let Ok(challenge) = HeaderValue::from_str(&challenge)
    {
        headers.insert(header::WWW_AUTHENTICATE, challenge);
    }
    response
}

/// The headers as Node reads them from a forwarded request: repeats are joined.
fn forwarded(headers: &HeaderMap, peer: IpAddr) -> Option<Map<String, Value>> {
    let headers = client_headers(headers, peer, false);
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
async fn ask(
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
    use crate::node_calls::test_link::FakeLink as _;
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
