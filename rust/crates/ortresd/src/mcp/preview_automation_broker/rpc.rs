//! The one broker of this server, which the browser connects to as its host.

use std::sync::{Arc, LazyLock};

use super::{PreviewAutomationBroker, make};

static BROKER: LazyLock<Arc<PreviewAutomationBroker>> = LazyLock::new(make::layer);

pub fn broker() -> Arc<PreviewAutomationBroker> {
    BROKER.clone()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use futures::StreamExt as _;
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use super::*;
    use crate::mcp::mcp_invocation_context::{
        McpInvocationScope, McpThreadCaller, McpThreadInvocationScope,
    };
    use crate::mcp::preview_automation_broker::{
        PreviewAutomationHost, PreviewAutomationInvokeInput, PreviewAutomationOperation,
    };

    async fn status(
        broker: &PreviewAutomationBroker,
        tab_id: Option<&str>,
        target: &Mutex<Option<String>>,
    ) -> Result<Value, Value> {
        let scope = McpInvocationScope {
            environment_id: "environment-1".to_owned(),
            capabilities: std::collections::HashSet::new(),
            issued_at: 0.0,
            request_namespace: String::new(),
            thread: None,
            client: None,
            linked_environments: None,
            runtime_mode_ceiling: None,
            workflows: false,
            origin: None,
            forge: None,
        };
        let thread = McpThreadCaller {
            thread_id: "thread-1".to_owned(),
            provider_session_id: "session-1".to_owned(),
            provider_instance_id: "codex".to_owned(),
            subagent: false,
        };
        let on_target_tab = |tab_id: Option<&str>| {
            *target.lock().unwrap() = tab_id.map(str::to_owned);
        };
        let invoked = broker
            .invoke(PreviewAutomationInvokeInput {
                scope: McpThreadInvocationScope {
                    scope: &scope,
                    thread: &thread,
                },
                operation: PreviewAutomationOperation::Status,
                input: json!({}),
                tab_id: tab_id.map(str::to_owned),
                timeout_ms: None,
                update_current_tab: None,
                on_target_tab: Some(&on_target_tab),
            })
            .await;
        invoked.map_err(|error| serde_json::to_value(error).unwrap())
    }

    fn host(value: Value) -> PreviewAutomationHost {
        serde_json::from_value(value).unwrap()
    }

    #[tokio::test]
    async fn the_browser_answers_what_the_tools_ask() {
        let broker = make::make();
        let mut events = broker.connect(
            host(json!({
                "clientId": "server-browser",
                "environmentId": "environment-1",
                "supportedOperations": ["status", "click"],
            })),
            None,
        );
        let connected = serde_json::to_value(events.next().await.unwrap()).unwrap();
        assert_eq!(connected["type"], "connected");
        let connection_id = connected["connectionId"].clone();
        let focus = json!({
            "clientId": "server-browser",
            "environmentId": "environment-1",
            "connectionId": connection_id,
            "focused": true,
            "liveTabs": [{ "threadId": "thread-1", "tabId": "tab_1", "visible": true }],
        });
        broker.focus_host(serde_json::from_value(focus).unwrap());

        let target = Mutex::new(None);
        let browser = async {
            let asked = serde_json::to_value(events.next().await.unwrap()).unwrap();
            assert_eq!(asked["request"]["tabId"], "tab_1");
            assert_eq!(asked["request"]["timeoutMs"], 15_000);
            let response = json!({
                "clientId": "server-browser",
                "connectionId": connection_id,
                "requestId": asked["request"]["requestId"],
                "ok": true,
                "result": { "tabId": "tab_1" },
            });
            broker.respond(serde_json::from_value(response).unwrap());
        };
        let (result, ()) = tokio::join!(status(&broker, Some("tab_1"), &target), browser);
        assert_eq!(result, Ok(json!({ "tabId": "tab_1" })));
        assert_eq!(target.into_inner().unwrap().as_deref(), Some("tab_1"));
    }

    #[tokio::test]
    async fn a_host_goes_with_its_stream_and_a_call_without_one_fails() {
        let broker = make::make();
        let target = Mutex::new(None);
        let failure = json!({
            "_tag": "PreviewAutomationNoAvailableHostError",
            "threadId": "thread-1",
            "operation": "status",
            "environmentId": "environment-1",
            "providerSessionId": "session-1",
            "providerInstanceId": "codex",
        });
        assert_eq!(status(&broker, None, &target).await, Err(failure.clone()));
        let host = host(json!({ "clientId": "server-browser", "environmentId": "environment-1" }));
        let mut events = broker.connect(host, None);
        assert!(events.next().await.is_some());
        drop(events);
        assert_eq!(status(&broker, None, &target).await, Err(failure));
    }
}
