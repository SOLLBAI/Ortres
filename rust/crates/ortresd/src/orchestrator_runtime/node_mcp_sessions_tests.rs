#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_provider::server_mcp_provider_sessions::make;
use ortres_provider::server_mcp_session::McpProviderSessionConfig;
use pretty_assertions::assert_eq;

use super::*;

const THREAD: &str = "thread";

fn told(sessions: &McpProviderSessions, method: &str, payload: Value) -> Value {
    tell(sessions, PREFIX, method, payload).unwrap()
}

fn set(sessions: &McpProviderSessions, provider_session_id: &str) {
    sessions.set(McpProviderSessionConfig {
        environment_id: "environment".to_owned(),
        thread_id: THREAD.to_owned(),
        provider_session_id: provider_session_id.to_owned(),
        provider_instance_id: "agent".to_owned(),
        project_id: None,
        agent_profile_id: None,
        endpoint: "http://127.0.0.1:1/mcp".to_owned(),
        authorization_header: "Bearer test".to_owned(),
        browser_tools_available: false,
        capabilities: None,
        agent_device_environment: None,
        inference_gateway: None,
        has_pending_wake: None,
    });
}

fn sent(epoch: &Value, provider_session_id: &str) -> Value {
    json!({
        "threadId": THREAD,
        "toolName": "send_to_user",
        "input": { "message": "Hello" },
        "output": { "sentMessage": "Hello" },
        "providerSessionId": provider_session_id,
        "epoch": epoch,
    })
}

fn result(sessions: &McpProviderSessions) -> Option<Value> {
    let input = json!({ "message": "Hello" });
    sessions.take_tool_result(THREAD, "send_to_user", &input, None)
}

#[test]
fn a_page_that_node_published_is_shown_by_the_agents_session() {
    let sessions = make();
    let reference = json!({
        "attachmentId": "page", "title": "Page", "height": 400, "heights": [[320, 500]],
    });
    let page = json!({
        "threadId": THREAD, "html": "<p>Page</p>", "title": "Page", "height": 400,
        "reference": reference,
    });
    let shown = || {
        let input = PageInput {
            html: Some(json!("<p>Page</p>")),
            title: Some(json!("Page")),
            height: Some(json!(400)),
            ..PageInput::default()
        };
        sessions.take_html_render(THREAD, &input, None)
    };
    assert_eq!(
        told(&sessions, "recordHtmlRender", page.clone()),
        json!(null)
    );
    let taken = shown().unwrap();
    assert_eq!(taken.attachment_id, "page");
    assert_eq!(taken.heights, Some(vec![(320.0, 500.0)]));

    // An interrupted publish leaves nothing to show.
    told(&sessions, "recordHtmlRender", page);
    let take = json!({ "threadId": THREAD, "reference": reference });
    assert_eq!(told(&sessions, "takeHtmlRender", take.clone()), json!(true));
    assert_eq!(told(&sessions, "takeHtmlRender", take), json!(false));
    assert_eq!(shown(), None);
}

#[test]
fn a_tool_result_counts_only_in_the_session_and_epoch_it_began_in() {
    let sessions = make();
    set(&sessions, "first");
    let thread = json!({ "threadId": THREAD });
    let epoch = told(&sessions, "toolResultEpoch", thread.clone());
    // Not the 0 that a list in Node would give.
    assert_eq!(epoch, json!(1));
    told(&sessions, "recordToolResult", sent(&epoch, "first"));
    assert_eq!(result(&sessions), Some(json!({ "sentMessage": "Hello" })));

    told(&sessions, "recordToolResult", sent(&json!(0), "first"));
    assert_eq!(result(&sessions), None);

    set(&sessions, "second");
    told(&sessions, "recordToolResult", sent(&epoch, "second"));
    let epoch = told(&sessions, "toolResultEpoch", thread);
    told(&sessions, "recordToolResult", sent(&epoch, "first"));
    assert_eq!(result(&sessions), None);
    told(&sessions, "recordToolResult", sent(&epoch, "second"));
    assert_eq!(result(&sessions), Some(json!({ "sentMessage": "Hello" })));
}

#[test]
fn a_payload_it_cannot_read_is_not_quoted() {
    let sessions = make();
    for method in METHODS {
        let refused = tell(&sessions, PREFIX, method, json!({ "html": "private" }));
        let expected = format!("Invalid payload for {PREFIX}{method}");
        assert_eq!(refused, Err(Failure::Die(json!(expected))));
    }
}

#[test]
fn every_method_has_a_route() {
    let router = routes(Router::new());
    for method in METHODS {
        assert!(router.handles(&format!("{PREFIX}{method}")));
    }
}
