//! `apps/server/src/mcp/toolkits/previewControls/handlers.test.ts`, and closing in the browser.

use pretty_assertions::assert_eq;

use super::*;
use crate::mcp::mcp_invocation_context::McpCapability;
use crate::mcp::toolkits::preview::handlers::tests::{Browser, scope, thread_id, threads};
use crate::preview::manager::{self, PreviewOpenInput};

async fn call(
    browser: &Browser,
    scope: &McpInvocationScope,
    manager: &PreviewManager,
    input: Input,
) -> ToolOutcome {
    let threads = threads(scope);
    let controls = Controls {
        scope,
        threads: &threads,
        broker: &browser.broker,
        manager: manager.clone(),
        without_node: false,
    };
    controls.answer(input).await
}

fn open(manager: &PreviewManager, thread_id: String, runtime: Option<PreviewRuntime>) -> String {
    let opened = manager.open(PreviewOpenInput {
        thread_id,
        url: None,
        viewport: None,
        profile_id: None,
        runtime,
        color_scheme: None,
        zoom_factor: None,
        reveal: None,
        automation_owner: None,
        before_publish: None,
    });
    opened.unwrap().tab_id
}

fn success(outcome: ToolOutcome) -> Value {
    match outcome {
        ToolOutcome::Success(value) => value,
        _ => panic!("no result"),
    }
}

fn failure(outcome: ToolOutcome) -> Value {
    match outcome {
        ToolOutcome::Failure(failure) => failure,
        _ => panic!("no failure"),
    }
}

#[tokio::test]
async fn lists_the_threads_tabs_in_pages() {
    let scope = scope();
    let browser = Browser::start(&scope, |_| Ok(Value::Null)).await;
    let manager = manager::make();
    for _ in 0..3 {
        open(&manager, thread_id(&scope), None);
    }
    open(&manager, "another".to_owned(), None);
    let page = |cursor| Input::List { cursor, limit: 2 };
    let first = success(call(&browser, &scope, &manager, page(0)).await);
    assert_eq!(first["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(first["nextCursor"], 2);
    assert_eq!(first["revision"], 4);
    let last = success(call(&browser, &scope, &manager, page(2)).await);
    assert_eq!(last["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(last["nextCursor"], Value::Null);
    assert_eq!(last["serverEpoch"], first["serverEpoch"]);
}

#[tokio::test]
async fn without_node_both_say_what_is_missing() {
    let mut scope = scope();
    scope.capabilities.remove(&McpCapability::Preview);
    let browser = Browser::start(&scope, |_| Ok(Value::Null)).await;
    let threads = threads(&scope);
    let controls = Controls {
        scope: &scope,
        threads: &threads,
        broker: &browser.broker,
        manager: manager::make(),
        without_node: true,
    };
    let list = Input::List {
        cursor: 0,
        limit: 1,
    };
    let close = Input::Close {
        tab_id: "tab".to_owned(),
    };
    for input in [list, close] {
        let refused = failure(controls.answer(input).await);
        let message = refused["message"].as_str().unwrap();
        assert!(message.starts_with("Browser tabs on the server need Node"));
    }
}

#[tokio::test]
async fn closes_a_tab_where_it_runs() {
    let scope = scope();
    let browser = Browser::start(&scope, |_| Ok(Value::Null)).await;
    let manager = manager::make();
    let thread = thread_id(&scope);
    let desktop = open(&manager, thread.clone(), None);
    let server = open(&manager, thread.clone(), Some(PreviewRuntime::Server));

    let close = |tab_id: &String| Input::Close {
        tab_id: tab_id.clone(),
    };
    let closed = call(&browser, &scope, &manager, close(&desktop)).await;
    assert_eq!(success(closed), json!({}));
    assert!(browser.asked().is_empty());
    let left = manager.list(PreviewListInput { thread_id: thread });
    assert_eq!(left.sessions.len(), 1);

    // The browser closes the session of its own tab.
    let closed = call(&browser, &scope, &manager, close(&server)).await;
    assert_eq!(success(closed), json!({}));
    assert_eq!(
        browser.asked(),
        [(PreviewAutomationOperation::Close, Some(server), json!({}))]
    );
}

#[tokio::test]
async fn needs_the_preview_capability() {
    let mut scope = scope();
    scope.capabilities.remove(&McpCapability::Preview);
    let browser = Browser::start(&scope, |_| Ok(Value::Null)).await;
    let manager = manager::make();
    let tab_id = open(&manager, thread_id(&scope), None);
    let list = Input::List {
        cursor: 0,
        limit: DEFAULT_LIMIT,
    };
    for input in [list, Input::Close { tab_id }] {
        let refused = failure(call(&browser, &scope, &manager, input).await);
        assert_eq!(refused["_tag"], "PreviewAutomationUnavailableError");
        assert_eq!(refused["capability"], "preview");
        assert_eq!(refused["threadId"], thread_id(&scope));
    }
    let listed = manager.list(PreviewListInput {
        thread_id: thread_id(&scope),
    });
    assert_eq!(listed.sessions.len(), 1);
}

#[test]
fn decodes_what_node_would_take_unchanged() {
    let list = |arguments: Value| decode_list(arguments.as_object().unwrap());
    let page = |cursor, limit| Some(Input::List { cursor, limit });
    assert_eq!(list(json!({})), page(0, DEFAULT_LIMIT));
    assert_eq!(list(json!({ "cursor": 3, "limit": 500 })), page(3, 50));
    for refused in [
        json!({ "cursor": -1 }),
        json!({ "limit": 0 }),
        json!({ "limit": 1.5 }),
        json!({ "cursor": null }),
        json!({ "tabId": "tab_1" }),
    ] {
        assert_eq!(list(refused), None);
    }
    let close = |arguments: Value| decode_close(arguments.as_object().unwrap());
    let tab_id = "tab_1".to_owned();
    assert_eq!(
        close(json!({ "tabId": "tab_1" })),
        Some(Input::Close { tab_id })
    );
    assert_eq!(close(json!({})), None);
    assert_eq!(close(json!({ "tabId": "tab_1 " })), None);
    assert_eq!(close(json!({ "tabId": "t".repeat(129) })), None);
}
