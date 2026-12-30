//! The one broker of this server, and `internal.previewAutomation.*`, with which Node reaches it
//! (apps/server/src/ortresd/OrtresdPreviews.ts). Beside Node the browser runs there and connects as the
//! broker's host. The tools that Node answers itself ask this broker too.

use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use futures::{FutureExt as _, StreamExt as _, stream};
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    PreviewAutomationBroker, PreviewAutomationConnectOptions, PreviewAutomationHost,
    PreviewAutomationHostFocus, PreviewAutomationInvokeInput, PreviewAutomationOperation,
    PreviewAutomationResponse, make,
};
use crate::mcp::mcp_invocation_context::{
    McpInvocationScope, McpThreadCaller, McpThreadInvocationScope,
};

const CONNECT: &str = "internal.previewAutomation.connect";
const FOCUS_HOST: &str = "internal.previewAutomation.focusHost";
const RESPOND: &str = "internal.previewAutomation.respond";
const INVOKE: &str = "internal.previewAutomation.invoke";

static BROKER: LazyLock<Arc<PreviewAutomationBroker>> = LazyLock::new(make::layer);

pub fn broker() -> Arc<PreviewAutomationBroker> {
    BROKER.clone()
}

/// A call of a tool that Node answers.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Invocation {
    environment_id: String,
    thread_id: String,
    provider_session_id: String,
    provider_instance_id: String,
    operation: PreviewAutomationOperation,
    input: Value,
    tab_id: Option<String>,
    timeout_ms: Option<u64>,
    update_current_tab: Option<bool>,
}

fn decode<T: DeserializeOwned>(tag: &str, payload: Value) -> Result<T, Failure> {
    // Without what is wrong with it: that can quote a page.
    serde_json::from_value(payload)
        .map_err(|_| Failure::Die(json!(format!("Invalid payload for {tag}"))))
}

fn encode(value: impl Serialize) -> Result<Value, Failure> {
    serde_json::to_value(value).map_err(|error| Failure::Die(json!(error.to_string())))
}

fn connect(broker: &Arc<PreviewAutomationBroker>, payload: Value) -> ChunkStream {
    let preferred = payload.get("preferred").and_then(Value::as_bool);
    match decode::<PreviewAutomationHost>(CONNECT, payload) {
        Ok(host) => broker
            .connect(host, Some(PreviewAutomationConnectOptions { preferred }))
            .map(|event| encode(event).map(|event| vec![event]))
            .boxed(),
        Err(failure) => stream::once(async { Err(failure) }).boxed(),
    }
}

async fn invoke(broker: &PreviewAutomationBroker, payload: Value) -> Result<Value, Failure> {
    let call: Invocation = decode(INVOKE, payload)?;
    // Node checked the caller. The broker reads only whose the call is.
    let scope = McpInvocationScope {
        environment_id: call.environment_id,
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
        thread_id: call.thread_id,
        provider_session_id: call.provider_session_id,
        provider_instance_id: call.provider_instance_id,
        subagent: false,
    };
    let target = Mutex::new(None);
    let on_target_tab = |tab_id: Option<&str>| {
        *target.lock().unwrap_or_else(PoisonError::into_inner) = tab_id.map(str::to_owned);
    };
    let invoked = broker
        .invoke(PreviewAutomationInvokeInput {
            scope: McpThreadInvocationScope {
                scope: &scope,
                thread: &thread,
            },
            operation: call.operation,
            input: call.input,
            tab_id: call.tab_id,
            timeout_ms: call.timeout_ms,
            update_current_tab: call.update_current_tab,
            on_target_tab: Some(&on_target_tab),
        })
        .await;
    match invoked {
        Ok(result) => {
            let mut answer = json!({ "result": result });
            let target = target.into_inner().unwrap_or_else(PoisonError::into_inner);
            if let Some(tab_id) = target {
                answer["targetTabId"] = json!(tab_id);
            }
            Ok(answer)
        }
        Err(error) => Err(Failure::Fail(encode(error)?)),
    }
}

fn node_routes_with(router: Router, broker: &Arc<PreviewAutomationBroker>) -> Router {
    let [connecting, focusing, responding, invoking] = [(); 4].map(|()| Arc::clone(broker));
    router
        .stream(CONNECT, move |payload, _| connect(&connecting, payload))
        .unary(FOCUS_HOST, move |payload, _| {
            let focus = decode::<PreviewAutomationHostFocus>(FOCUS_HOST, payload);
            let focused = focus.map(|focus| focusing.focus_host(focus));
            async move { focused.map(|()| Value::Null) }.boxed()
        })
        .unary(RESPOND, move |payload, _| {
            let response = decode::<PreviewAutomationResponse>(RESPOND, payload);
            let responded = response.map(|response| responding.respond(response));
            async move { responded.map(|()| Value::Null) }.boxed()
        })
        .unary(INVOKE, move |payload, _| {
            let broker = Arc::clone(&invoking);
            async move { invoke(&broker, payload).await }.boxed()
        })
}

/// The internal methods of Node's `PreviewAutomationBroker`.
pub fn node_routes(router: Router) -> Router {
    node_routes_with(router, &BROKER)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use ortres_protocol::server::Session;
    use pretty_assertions::assert_eq;

    use super::*;

    fn request(id: &str, tag: &str, payload: &Value) -> Value {
        json!({ "_tag": "Request", "id": id, "tag": tag, "payload": payload, "headers": [] })
    }

    fn session(broker: &Arc<PreviewAutomationBroker>) -> Session {
        let router = node_routes_with(Router::new(), broker);
        Session::new(Arc::new(router), Vec::new())
    }

    fn call(operation: &str) -> Value {
        json!({
            "environmentId": "environment-1",
            "threadId": "thread-1",
            "providerSessionId": "session-1",
            "providerInstanceId": "codex",
            "operation": operation,
            "input": {},
        })
    }

    async fn answer(session: &mut Session, id: &str, tag: &str, payload: &Value) -> Value {
        assert!(session.handle_value(&request(id, tag, payload)).is_empty());
        session.next().await.encode()["exit"].clone()
    }

    #[tokio::test]
    async fn nodes_browser_answers_what_nodes_tools_ask() {
        let broker = make::make();
        let mut browser = session(&broker);
        let mut tools = session(&broker);
        let host = json!({
            "clientId": "server-browser",
            "environmentId": "environment-1",
            "supportedOperations": ["status", "click"],
            "preferred": true,
        });
        browser.handle_value(&request("1", CONNECT, &host));
        let connected = browser.next().await.encode();
        assert_eq!(connected["values"][0]["type"], "connected");
        let connection_id = connected["values"][0]["connectionId"].clone();
        browser.handle_value(&json!({ "_tag": "Ack", "requestId": "1" }));
        let focus = json!({
            "clientId": "server-browser",
            "environmentId": "environment-1",
            "connectionId": connection_id,
            "focused": true,
            "liveTabs": [{ "threadId": "thread-1", "tabId": "tab_1", "visible": true }],
        });
        let focused = answer(&mut browser, "2", FOCUS_HOST, &focus).await;
        assert_eq!(focused, json!({ "_tag": "Success", "value": null }));

        let mut status = call("status");
        status["tabId"] = json!("tab_1");
        tools.handle_value(&request("1", INVOKE, &status));
        let asked = browser.next().await.encode()["values"][0].clone();
        assert_eq!(asked["request"]["tabId"], "tab_1");
        assert_eq!(asked["request"]["timeoutMs"], 15_000);
        let response = json!({
            "clientId": "server-browser",
            "connectionId": connection_id,
            "requestId": asked["request"]["requestId"],
            "ok": true,
            "result": { "tabId": "tab_1" },
        });
        answer(&mut browser, "3", RESPOND, &response).await;
        assert_eq!(
            tools.next().await.encode()["exit"],
            json!({
                "_tag": "Success",
                "value": { "result": { "tabId": "tab_1" }, "targetTabId": "tab_1" },
            })
        );
    }

    #[tokio::test]
    async fn a_call_without_a_browser_fails_as_node_words_it() {
        let broker = make::make();
        let mut tools = session(&broker);
        let exit = answer(&mut tools, "1", INVOKE, &call("status")).await;
        let failure = json!({
            "_tag": "PreviewAutomationNoAvailableHostError",
            "threadId": "thread-1",
            "operation": "status",
            "environmentId": "environment-1",
            "providerSessionId": "session-1",
            "providerInstanceId": "codex",
        });
        assert_eq!(
            exit,
            json!({ "_tag": "Failure", "cause": [{ "_tag": "Fail", "error": failure }] })
        );
        let mut unknown = call("status");
        unknown["operation"] = json!("fly");
        let exit = answer(&mut tools, "2", INVOKE, &unknown).await;
        assert_eq!(exit["cause"][0]["_tag"], "Die");
    }

    #[tokio::test]
    async fn the_host_goes_with_its_stream() {
        let broker = make::make();
        let host = json!({ "clientId": "server-browser", "environmentId": "environment-1" });
        let mut events = connect(&broker, host);
        assert!(events.next().await.unwrap().is_ok());
        drop(events);
        let mut tools = session(&broker);
        let exit = answer(&mut tools, "1", INVOKE, &call("status")).await;
        let tag = &exit["cause"][0]["error"]["_tag"];
        assert_eq!(tag, "PreviewAutomationNoAvailableHostError");
    }
}
