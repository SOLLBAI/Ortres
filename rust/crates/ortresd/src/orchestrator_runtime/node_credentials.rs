#![allow(dead_code)]

//! `McpSessionRegistry` of the orchestrator. Node keeps the credentials: it checks them for `/mcp`
//! and answers the inference gateway (apps/server/src/ortresd/OrtresdThreadCredentials.ts).

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_orchestration::provider_session_manager::{
    InferenceCaller, IssueMcpCredentialInput, ProviderSessionMcpRegistry, ResolvedMcpCredential,
};
use ortres_orchestration::run_execution_service::RunExecutionMcpSessions;
use ortres_provider::server_mcp_session::{InferenceGatewayCredential, McpProviderSessionConfig};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::mcp::http_server::LOCAL_ENDPOINT;
use crate::node_calls::{NodeCallError, NodeCalls};

pub const CREDENTIALS: &str = "orchestrationCredentials";
const TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_AFTER: Duration = Duration::from_millis(250);
const TELL_ATTEMPTS: usize = 3;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Gateway {
    server_id: String,
    base_url: String,
    token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Issued {
    environment_id: String,
    thread_id: String,
    provider_session_id: String,
    provider_instance_id: String,
    endpoint: String,
    authorization_header: String,
    browser_tools_available: bool,
    capabilities: HashSet<String>,
    inference_gateway: Option<Gateway>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Resolved {
    thread_id: String,
    provider_instance_id: String,
    subagent: bool,
    capabilities: HashSet<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Inference {
    server_id: String,
    routes_to_server: bool,
}

pub struct NodeCredentials(pub Arc<NodeCalls>);

/// `HostPorts::routes_alike`. Node compared the routes when it answered [`InferenceCaller`],
/// because the settings here do not show that a key changed.
pub fn routes_alike(pinned: &Value, _current: &Value) -> bool {
    *pinned == Value::Bool(true)
}

/// `None` when Node did not answer, or not with a `T`.
async fn ask<T: DeserializeOwned>(node: &NodeCalls, request: &Value) -> Option<T> {
    let answer = node.call(CREDENTIALS, request.clone(), TIMEOUT).await;
    serde_json::from_value(answer.ok()?).ok()
}

/// Without an answer nothing is known of a credential, so this waits for one. Drop it to stop.
async fn answer<T: DeserializeOwned>(node: &NodeCalls, request: Value) -> T {
    let mut warned = false;
    loop {
        if let Some(answer) = ask(node, &request).await {
            return answer;
        }
        if !warned {
            // Not the request: it can hold a token.
            tracing::warn!("Node did not answer for a thread's credential. Asking again.");
            warned = true;
        }
        tokio::time::sleep(RETRY_AFTER).await;
    }
}

/// Gives up after a few times: without Node its credentials are gone too, and a session that
/// closes must not wait for it.
async fn tell(node: &NodeCalls, request: Value) {
    let mut attempts = 0;
    while attempts < TELL_ATTEMPTS {
        match node.call(CREDENTIALS, request.clone(), TIMEOUT).await {
            Ok(_) => return,
            // It has not heard of this yet, and its credentials are not gone.
            Err(NodeCallError::Busy) => {}
            Err(_) => attempts += 1,
        }
        tokio::time::sleep(RETRY_AFTER).await;
    }
    tracing::warn!(op = %request["op"], "Node did not confirm a change of a thread's credential.");
}

impl ProviderSessionMcpRegistry for NodeCredentials {
    fn issue(&self, input: IssueMcpCredentialInput) -> BoxFuture<'_, McpProviderSessionConfig> {
        let request = json!({
            "op": "issue",
            "threadId": input.thread_id,
            "providerInstanceId": input.provider_instance_id,
            "browserToolsAvailable": input.browser_tools_available,
            "capabilities": input.capabilities,
            "subagent": input.subagent,
            "inferenceServerId": input.inference_server.map(|server| server.id),
        });
        Box::pin(async move {
            let issued: Issued = answer(&self.0, request).await;
            McpProviderSessionConfig {
                environment_id: issued.environment_id,
                thread_id: issued.thread_id,
                provider_session_id: issued.provider_session_id,
                provider_instance_id: issued.provider_instance_id,
                project_id: None,
                agent_profile_id: None,
                // `/mcp` passes on to Node what this process does not answer.
                endpoint: LOCAL_ENDPOINT.get().cloned().unwrap_or(issued.endpoint),
                authorization_header: issued.authorization_header,
                browser_tools_available: issued.browser_tools_available,
                capabilities: Some(issued.capabilities),
                agent_device_environment: None,
                inference_gateway: issued.inference_gateway.map(|gateway| {
                    InferenceGatewayCredential {
                        server_id: gateway.server_id,
                        base_url: gateway.base_url,
                        token: gateway.token,
                    }
                }),
                has_pending_wake: None,
            }
        })
    }

    fn resolve<'a>(&'a self, raw_token: &'a str) -> BoxFuture<'a, Option<ResolvedMcpCredential>> {
        let request = json!({ "op": "resolve", "token": raw_token });
        Box::pin(async move {
            let resolved: Option<Resolved> = answer(&self.0, request).await;
            resolved.map(|resolved| ResolvedMcpCredential {
                thread_id: resolved.thread_id,
                provider_instance_id: resolved.provider_instance_id,
                subagent: resolved.subagent,
                capabilities: resolved.capabilities,
            })
        })
    }

    fn resolve_inference<'a>(
        &'a self,
        raw_token: &'a str,
    ) -> BoxFuture<'a, Option<InferenceCaller>> {
        let request = json!({ "op": "resolveInference", "token": raw_token });
        Box::pin(async move {
            let caller: Option<Inference> = answer(&self.0, request).await;
            caller.map(|caller| InferenceCaller {
                server_id: caller.server_id,
                pinned: Value::Bool(caller.routes_to_server),
            })
        })
    }

    fn revoke_provider_session<'a>(&'a self, provider_session_id: &'a str) -> BoxFuture<'a, ()> {
        let request =
            json!({ "op": "revokeProviderSession", "providerSessionId": provider_session_id });
        Box::pin(tell(&self.0, request))
    }

    fn revoke_thread<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(tell(
            &self.0,
            json!({ "op": "revokeThread", "threadId": thread_id }),
        ))
    }
}

impl RunExecutionMcpSessions for NodeCredentials {
    fn touch_active_mcp_thread(&self, thread_id: &str) -> BoxFuture<'static, ()> {
        let node = Arc::clone(&self.0);
        let request = json!({ "op": "touch", "threadId": thread_id });
        Box::pin(async move {
            // The next turn touches it again.
            let _ = ask::<()>(&node, &request).await;
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use futures::StreamExt as _;
    use ortres_orchestration::provider_session_manager::PinnedInferenceServer;
    use ortres_protocol::message::Exit;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::node_calls::MAX_PENDING;

    /// Runs `call` while Node gives `answers` in turn, and returns the requests it got.
    async fn with_node<T>(
        answers: Vec<Exit>,
        call: impl AsyncFnOnce(NodeCredentials) -> T,
    ) -> (T, Vec<Value>) {
        let node = Arc::<NodeCalls>::default();
        let mut requests = node.subscribe();
        let answering = async {
            let mut got = Vec::new();
            for answer in answers {
                let request = requests.next().await.unwrap().unwrap().remove(0);
                assert_eq!(request["tag"], json!(CREDENTIALS));
                node.answer(request["id"].as_u64().unwrap(), answer);
                got.push(request["payload"].clone());
            }
            got
        };
        tokio::join!(call(NodeCredentials(Arc::clone(&node))), answering)
    }

    fn input() -> IssueMcpCredentialInput {
        IssueMcpCredentialInput {
            thread_id: "thread-1".to_owned(),
            provider_instance_id: "replay".to_owned(),
            browser_tools_available: true,
            capabilities: HashSet::from(["preview".to_owned()]),
            subagent: false,
            inference_server: Some(PinnedInferenceServer {
                id: "local".to_owned(),
                config: json!({ "apiKey": "must-stay-here" }),
            }),
        }
    }

    #[tokio::test]
    async fn waits_for_nodes_credential_and_names_only_the_linked_server() {
        let issued = json!({
            "environmentId": "environment-1",
            "threadId": "thread-1",
            "providerSessionId": "session-1",
            "providerInstanceId": "replay",
            "endpoint": "http://127.0.0.1:1/mcp",
            "authorizationHeader": "Bearer token",
            "browserToolsAvailable": true,
            "capabilities": ["preview"],
            "inferenceGateway": { "serverId": "local", "baseUrl": "http://127.0.0.1:1/v1", "token": "gateway" },
        });
        let answers = vec![Exit::die("not registered yet"), Exit::Success(issued)];
        let (config, requests) = with_node(answers, async |credentials| {
            credentials.issue(input()).await
        })
        .await;
        assert_eq!(config.provider_session_id, "session-1");
        assert_eq!(config.authorization_header, "Bearer token");
        assert_eq!(config.inference_gateway.unwrap().token, "gateway");
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[1]["inferenceServerId"], json!("local"));
        assert!(!requests[1].to_string().contains("must-stay-here"));
    }

    #[tokio::test]
    async fn takes_nodes_word_on_where_a_credential_routes() {
        for routes in [true, false] {
            let answer = json!({ "serverId": "local", "routesToServer": routes });
            let (caller, _) = with_node(vec![Exit::Success(answer)], async |credentials| {
                credentials.resolve_inference("token").await
            })
            .await;
            let caller = caller.unwrap();
            assert_eq!(caller.server_id, "local");
            assert_eq!(routes_alike(&caller.pinned, &json!({})), routes);
        }
    }

    #[tokio::test]
    async fn a_revoked_credential_resolves_to_nothing() {
        let answers = vec![Exit::Success(Value::Null), Exit::Success(Value::Null)];
        let (resolved, requests) = with_node(answers, async |credentials| {
            credentials.revoke_thread("thread-1").await;
            credentials.resolve("token").await
        })
        .await;
        assert_eq!(resolved, None);
        assert_eq!(
            requests[0],
            json!({ "op": "revokeThread", "threadId": "thread-1" })
        );
    }

    #[tokio::test(start_paused = true)]
    async fn closing_a_session_does_not_wait_for_a_node_that_is_gone() {
        NodeCredentials(Arc::default())
            .revoke_thread("thread-1")
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn revokes_once_a_busy_node_takes_requests_again() {
        let node = Arc::<NodeCalls>::default();
        let mut requests = node.subscribe();
        let others = (0..MAX_PENDING).map(|_| node.call("other", Value::Null, 2 * TIMEOUT));
        let others = futures::future::join_all(others);
        let credentials = NodeCredentials(Arc::clone(&node));
        let answering = async {
            while let Some(Ok(asked)) = requests.next().await {
                if let Some(request) = asked.iter().find(|request| request["tag"] == CREDENTIALS) {
                    node.answer(request["id"].as_u64().unwrap(), Exit::Success(Value::Null));
                    return request["payload"].clone();
                }
            }
            Value::Null
        };
        let revoking = credentials.revoke_thread("thread-1");
        let told = tokio::time::timeout(4 * TIMEOUT, answering);
        let (_, (), told) = tokio::join!(others, revoking, told);
        assert_eq!(told.unwrap()["op"], "revokeThread");
    }
}
