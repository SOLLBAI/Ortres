#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;

use pretty_assertions::assert_eq;

use super::super::mcp_app_requests::McpAppRequestErrorReason;
use super::*;

/// Answers every request with the error it holds, or with a fixed success.
#[derive(Default)]
struct Requests(Option<McpAppRequestError>);

impl Requests {
    fn answer<'a, T: Send + 'a>(&self, success: T) -> BoxFuture<'a, Result<T, McpAppRequestError>> {
        let answer = self.0.clone().map_or(Ok(success), Err);
        std::future::ready(answer).boxed()
    }
}

impl McpAppCalls for Requests {
    fn call_tool<'a>(
        &'a self,
        _: McpAppCallToolInput,
    ) -> BoxFuture<'a, Result<McpAppCallToolResult, McpAppRequestError>> {
        self.answer(McpAppCallToolResult {
            content: vec![json!({"type": "text", "text": "ok"})],
            structured_content: Some(json!({"n": 1})),
            is_error: Some(false),
            _meta: None,
        })
    }

    fn tool_info<'a>(
        &'a self,
        _: McpAppToolInfoInput,
    ) -> BoxFuture<'a, Result<McpAppToolInfo, McpAppRequestError>> {
        self.answer(McpAppToolInfo {
            callable: true,
            read_only: false,
            title: Some("Refresh".to_owned()),
            tool: Some(json!({"name": "refresh", "inputSchema": {"type": "object"}})),
        })
    }

    fn read_resource<'a>(
        &'a self,
        _: McpAppReadResourceInput,
    ) -> BoxFuture<'a, Result<McpAppReadResourceResult, McpAppRequestError>> {
        self.answer(McpAppReadResourceResult {
            contents: vec![json!({"uri": "ui://a", "text": "<p>"})],
        })
    }

    fn update_model_context<'a>(
        &'a self,
        _: McpAppUpdateModelContextInput,
    ) -> BoxFuture<'a, Result<(), McpAppRequestError>> {
        self.answer(())
    }
}

struct SignIns {
    authorization_url: Option<&'static str>,
    error: Option<ProviderMcpSignInError>,
}

const NOW: &str = "2026-01-01T00:00:00.000Z";

impl McpSignIns for SignIns {
    fn start<'a>(
        &'a self,
        _: ProviderMcpSignInStartInput,
    ) -> BoxFuture<'a, Result<ProviderMcpSignInStartResult, ProviderMcpSignInError>> {
        let success = ProviderMcpSignInStartResult {
            authorization_url: self.authorization_url.map(str::to_owned),
            signed_in_at: self.authorization_url.is_none().then(|| NOW.to_owned()),
        };
        std::future::ready(self.error.clone().map_or(Ok(success), Err)).boxed()
    }

    fn complete<'a>(
        &'a self,
        _: ProviderMcpSignInCompleteInput,
    ) -> BoxFuture<'a, Result<ProviderMcpSignInCompleteResult, ProviderMcpSignInError>> {
        let success = ProviderMcpSignInCompleteResult {
            signed_in_at: NOW.to_owned(),
        };
        std::future::ready(self.error.clone().map_or(Ok(success), Err)).boxed()
    }
}

fn wire(answer: Result<Value, Failure>) -> String {
    match answer {
        Ok(value) => format!("ok {value}"),
        Err(Failure::Fail(error)) => format!("fail {error}"),
        Err(Failure::Die(defect)) => format!("die {defect}"),
    }
}

fn failing(
    reason: McpAppRequestErrorReason,
    cause: Option<Arc<dyn Error + Send + Sync>>,
) -> Requests {
    Requests(Some(McpAppRequestError {
        thread_id: "thread".to_owned(),
        reason,
        cause,
    }))
}

fn payload(extra: Value) -> Value {
    let mut payload = json!({"threadId": " thread ", "itemId": "item"});
    for (key, value) in extra.as_object().unwrap() {
        payload[key.as_str()] = value.clone();
    }
    payload
}

fn call_input() -> McpAppCallToolInput {
    read_call_tool(&payload(json!({"name": "refresh", "arguments": {}}))).unwrap()
}

fn info_input() -> McpAppToolInfoInput {
    read_tool_info(&payload(json!({"name": "refresh"}))).unwrap()
}

fn resource_input() -> McpAppReadResourceInput {
    read_read_resource(&payload(json!({"uri": "ui://a"}))).unwrap()
}

fn context_input() -> McpAppUpdateModelContextInput {
    read_update_model_context(&payload(json!({"conversationThreadId": "thread"}))).unwrap()
}

fn sign_in_payload() -> Value {
    json!({
        "threadId": "thread",
        "providerThreadId": " provider-thread ",
        "server": " linear ",
        "callbackUrl": " http://localhost/callback?code=c ",
    })
}

fn start_input() -> ProviderMcpSignInStartInput {
    read_sign_in_start(&sign_in_payload()).unwrap()
}

fn complete_input() -> ProviderMcpSignInCompleteInput {
    read_sign_in_complete(&sign_in_payload()).unwrap()
}

#[test]
fn app_payloads_are_trimmed() {
    let input = call_input();
    assert_eq!(input.thread_id, "thread");
    assert_eq!(input.item_id, "item");
    assert_eq!(input.name, "refresh");
    let context = context_input();
    assert_eq!(context.content, None);
    assert_eq!(context.structured_content, None);
}

#[test]
fn app_payloads_node_refuses_are_refused() {
    for extra in [
        json!({"name": "refresh"}),
        json!({"name": "refresh", "arguments": null}),
        json!({"name": "refresh", "arguments": []}),
        json!({"name": "  ", "arguments": {}}),
        json!({"name": "refresh", "arguments": {}, "threadId": 1}),
    ] {
        assert!(read_call_tool(&payload(extra.clone())).is_none(), "{extra}");
    }
    assert!(read_tool_info(&payload(json!({}))).is_none());
    assert!(read_read_resource(&payload(json!({"uri": ""}))).is_none());
    for extra in [
        json!({}),
        json!({"conversationThreadId": "thread", "content": null}),
        json!({"conversationThreadId": "thread", "content": {}}),
        json!({"conversationThreadId": "thread", "structuredContent": null}),
        json!({"conversationThreadId": "thread", "structuredContent": []}),
    ] {
        let read = read_update_model_context(&payload(extra.clone()));
        assert!(read.is_none(), "{extra}");
    }
}

#[test]
fn sign_in_payloads_are_trimmed_and_bounded() {
    let input = complete_input();
    assert_eq!(input.target.provider_thread_id, "provider-thread");
    assert_eq!(input.target.server, "linear");
    assert_eq!(input.callback_url, "http://localhost/callback?code=c");
    for (key, value) in [
        ("server", json!("s".repeat(257))),
        ("callbackUrl", json!("u".repeat(16_385))),
        ("callbackUrl", json!(" ")),
        ("providerThreadId", Value::Null),
    ] {
        let mut payload = sign_in_payload();
        payload[key] = value;
        assert!(read_sign_in_complete(&payload).is_none(), "{key}");
    }
    let mut payload = sign_in_payload();
    payload["server"] = json!("s".repeat(256));
    assert!(read_sign_in_start(&payload).is_some());
}

#[tokio::test]
async fn successes_keep_the_contracts_key_order() {
    let requests = Requests::default();
    assert_eq!(
        wire(call_tool(&requests, call_input()).await),
        r#"ok {"content":[{"type":"text","text":"ok"}],"structuredContent":{"n":1},"isError":false}"#
    );
    assert_eq!(
        wire(tool_info(&requests, info_input()).await),
        r#"ok {"callable":true,"readOnly":false,"title":"Refresh","tool":{"name":"refresh","inputSchema":{"type":"object"}}}"#
    );
    assert_eq!(
        wire(read_resource(&requests, resource_input()).await),
        r#"ok {"contents":[{"uri":"ui://a","text":"<p>"}]}"#
    );
    assert_eq!(
        wire(update_model_context(&requests, context_input()).await),
        "ok null"
    );
}

#[tokio::test]
async fn a_refused_tool_call_has_no_cause() {
    let requests = failing(McpAppRequestErrorReason::ToolNotCallable, None);
    assert_eq!(
        wire(call_tool(&requests, call_input()).await),
        r#"fail {"_tag":"McpAppRequestError","threadId":"thread","reason":"tool-not-callable"}"#
    );
}

#[tokio::test]
async fn a_stopped_session_carries_the_adapters_error() {
    let cause = ProviderAdapterV2Error::SessionStopped {
        driver: "claudeAgent".to_owned(),
    };
    let requests = failing(
        McpAppRequestErrorReason::SessionStopped,
        Some(Arc::new(cause)),
    );
    assert_eq!(
        wire(read_resource(&requests, resource_input()).await),
        r#"fail {"_tag":"McpAppRequestError","threadId":"thread","reason":"session-stopped","cause":{"name":"ProviderAdapterSessionStoppedError","message":"No running claudeAgent session owns this thread."}}"#
    );
}

#[tokio::test]
async fn a_failed_read_carries_the_orchestrators_error() {
    let cause = OrchestratorError::Projection {
        thread_id: "thread".to_owned(),
        cause: None,
    };
    let requests = failing(
        McpAppRequestErrorReason::RequestFailed,
        Some(Arc::new(cause)),
    );
    assert_eq!(
        wire(tool_info(&requests, info_input()).await),
        r#"fail {"_tag":"McpAppRequestError","threadId":"thread","reason":"request-failed","cause":{"name":"OrchestratorProjectionError","message":"Failed to load orchestration projection for thread thread."}}"#
    );
}

#[tokio::test]
async fn too_large_a_model_context_says_so_in_its_cause() {
    let cause: Box<dyn Error + Send + Sync> = "Model context is too large.".into();
    let requests = failing(
        McpAppRequestErrorReason::RequestFailed,
        Some(Arc::from(cause)),
    );
    assert_eq!(
        wire(update_model_context(&requests, context_input()).await),
        r#"fail {"_tag":"McpAppRequestError","threadId":"thread","reason":"request-failed","cause":{"name":"Error","message":"Model context is too large."}}"#
    );
}

#[tokio::test]
async fn a_sign_in_starts_and_completes() {
    let pending = SignIns {
        authorization_url: Some("https://auth.example/approve"),
        error: None,
    };
    assert_eq!(
        wire(sign_in_start(&pending, start_input()).await),
        r#"ok {"authorizationUrl":"https://auth.example/approve","signedInAt":null}"#
    );
    let signed_in = SignIns {
        authorization_url: None,
        error: None,
    };
    assert_eq!(
        wire(sign_in_start(&signed_in, start_input()).await),
        r#"ok {"authorizationUrl":null,"signedInAt":"2026-01-01T00:00:00.000Z"}"#
    );
    assert_eq!(
        wire(sign_in_complete(&signed_in, complete_input()).await),
        r#"ok {"signedInAt":"2026-01-01T00:00:00.000Z"}"#
    );
}

#[tokio::test]
async fn a_failed_sign_in_shows_only_the_server_and_detail() {
    let failing = SignIns {
        authorization_url: None,
        error: Some(ProviderMcpSignInError {
            server: "linear".to_owned(),
            detail: "Couldn't start the sign-in to linear.".to_owned(),
        }),
    };
    let expected = r#"fail {"_tag":"ProviderMcpSignInError","server":"linear","detail":"Couldn't start the sign-in to linear."}"#;
    assert_eq!(wire(sign_in_start(&failing, start_input()).await), expected);
    assert_eq!(
        wire(sign_in_complete(&failing, complete_input()).await),
        expected
    );
}

#[tokio::test]
async fn an_address_that_is_not_a_web_page_is_never_sent() {
    let script = SignIns {
        authorization_url: Some("javascript:alert(1)"),
        error: None,
    };
    assert_eq!(
        wire(sign_in_start(&script, start_input()).await),
        r#"die {"name":"SchemaError","message":"authorizationUrl is not a sign-in address."}"#
    );
}
