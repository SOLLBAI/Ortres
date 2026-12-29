//! The tools over a broker whose browser is a function.

use std::sync::Arc;

use futures::StreamExt as _;
use pretty_assertions::assert_eq;
use tokio::task::JoinHandle;

use super::*;
use crate::mcp::preview_automation_broker::{
    PreviewAutomationHost, PreviewAutomationRequest, PreviewAutomationResponse,
    PreviewAutomationResponseError, PreviewAutomationStreamEvent, make,
};
use crate::mcp::thread_access::tests::{Threads, live_thread_shell};
use crate::mcp::toolkits::tasks::handlers::tests::scope as tasks_scope;

type Answer = Result<Value, PreviewAutomationResponseError>;
type Asked = Arc<Mutex<Vec<PreviewAutomationRequest>>>;

/// The caller of the tools, with the capability they need.
pub(crate) fn scope() -> McpInvocationScope {
    let mut scope = tasks_scope();
    scope.capabilities.insert(McpCapability::Preview);
    scope
}

pub(crate) fn thread_id(scope: &McpInvocationScope) -> String {
    scope.thread.as_ref().unwrap().thread_id.clone()
}

pub(crate) fn threads(scope: &McpInvocationScope) -> Threads {
    let own = scope.thread.as_ref();
    Threads::of(own.map(|thread| live_thread_shell(&thread.thread_id)))
}

/// A broker whose browser answers each request with `answer`.
pub(crate) struct Browser {
    pub broker: Arc<PreviewAutomationBroker>,
    pub asked: Asked,
    serving: JoinHandle<()>,
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.serving.abort();
    }
}

impl Browser {
    pub(crate) async fn start(
        scope: &McpInvocationScope,
        answer: fn(&PreviewAutomationRequest) -> Answer,
    ) -> Self {
        use Operation as O;
        let broker = make::make();
        let host = PreviewAutomationHost {
            client_id: "server-browser".to_owned(),
            environment_id: scope.environment_id.clone(),
            supported_operations: Some(vec![
                O::Status,
                O::Open,
                O::Navigate,
                O::Snapshot,
                O::Click,
                O::Select,
                O::Evaluate,
                O::WaitFor,
                O::RecordingStop,
                O::Resize,
                O::Dialog,
                O::Close,
            ]),
        };
        let mut events = broker.connect(host, None);
        assert!(matches!(
            events.next().await,
            Some(PreviewAutomationStreamEvent::Connected { .. })
        ));
        let asked = Asked::default();
        let (seen, answering) = (Arc::clone(&asked), Arc::clone(&broker));
        let serving = tokio::spawn(async move {
            while let Some(event) = events.next().await {
                let PreviewAutomationStreamEvent::Request {
                    connection_id,
                    request,
                } = event
                else {
                    continue;
                };
                let answer = answer(&request);
                let request_id = request.request_id.clone();
                seen.lock().unwrap().push(request);
                let (result, error) = match answer {
                    Ok(result) => (Some(result), None),
                    Err(error) => (None, Some(error)),
                };
                answering.respond(PreviewAutomationResponse {
                    client_id: "server-browser".to_owned(),
                    connection_id,
                    request_id,
                    ok: error.is_none(),
                    result,
                    error,
                });
            }
        });
        Self {
            broker,
            asked,
            serving,
        }
    }

    /// What was asked: the operation, its tab and its input.
    pub(crate) fn asked(&self) -> Vec<(Operation, Option<String>, Value)> {
        let asked = self.asked.lock().unwrap();
        asked
            .iter()
            .map(|asked| (asked.operation, asked.tab_id.clone(), asked.input.clone()))
            .collect()
    }

    async fn call(&self, scope: &McpInvocationScope, tool: Tool, arguments: Value) -> ToolOutcome {
        let threads = threads(scope);
        let preview = Preview {
            scope,
            threads: &threads,
            broker: &self.broker,
            state_dir: Path::new("unused"),
            without_node: false,
        };
        preview.answer(tool, arguments.as_object().unwrap()).await
    }
}

fn status(tab_id: &Value) -> Value {
    json!({
        "available": true,
        "visible": true,
        "tabId": tab_id,
        "url": "https://example.com/",
        "title": "Example",
        "loading": false,
    })
}

fn success(outcome: ToolOutcome) -> Value {
    match outcome {
        ToolOutcome::Success(value) => value,
        ToolOutcome::ErrorText(message) => panic!("refused: {message}"),
        _ => panic!("no result"),
    }
}

fn message(outcome: ToolOutcome) -> String {
    match outcome {
        ToolOutcome::ErrorText(message) => message,
        _ => panic!("no refusal"),
    }
}

/// A page on `tab_1` that does what it is asked.
fn page(request: &PreviewAutomationRequest) -> Answer {
    Ok(match request.operation {
        Operation::Select => json!({ "selected": ["a"], "internal": 1 }),
        Operation::Evaluate => json!({ "tabId": "of the page" }),
        Operation::Resize => json!({ "tabId": "tab_1", "setting": { "_tag": "fill" } }),
        Operation::Click | Operation::WaitFor => Value::Null,
        _ => {
            let mut status = status(&json!("tab_1"));
            status["internal"] = json!(1);
            status
        }
    })
}

fn icon() -> Value {
    json!({ "_tag": "website", "pageUrl": "https://example.com/" })
}

#[tokio::test]
async fn without_node_no_tool_leads_to_a_retry() {
    let mut scope = scope();
    scope.capabilities.remove(&McpCapability::Preview);
    let threads = threads(&scope);
    let broker = make::make();
    let preview = Preview {
        scope: &scope,
        threads: &threads,
        broker: &broker,
        state_dir: Path::new("unused"),
        without_node: true,
    };
    let needs_node = "Browser tabs on the server need Node";
    // Node would word the refusal of these arguments, and there is none to ask.
    for arguments in [json!({}), json!({ "unknown": 1 })] {
        for tool in [Tool::Act, Tool::Status, Tool::Open, Tool::RecordingStop] {
            let refused = message(preview.answer(tool, arguments.as_object().unwrap()).await);
            assert!(refused.starts_with(needs_node), "{refused}");
            assert!(refused.contains("do not retry"), "{refused}");
        }
    }
    let ToolOutcome::ContentError {
        content,
        structured,
    } = preview.answer(Tool::Snapshot, &Map::new()).await
    else {
        panic!("no refusal");
    };
    let text = content[0]["text"].as_str().unwrap();
    assert!(text.contains(needs_node), "{text}");
    let said = structured["error"]["message"].as_str().unwrap();
    assert!(said.starts_with(needs_node), "{said}");
}

#[tokio::test]
async fn an_action_answers_with_the_icon_of_its_page() {
    let scope = scope();
    let browser = Browser::start(&scope, page).await;
    let click = json!({ "action": "click", "tabId": "tab_1", "locator": "a", "timeoutMs": 50 });
    let clicked = browser.call(&scope, Tool::Act, click).await;
    assert_eq!(success(clicked), json!({ "toolIcon": icon() }));
    let input = json!({ "locator": "a", "timeoutMs": 50 });
    let tab = || Some("tab_1".to_owned());
    assert_eq!(
        browser.asked(),
        [
            (Operation::Click, tab(), input),
            (Operation::Status, tab(), json!({})),
        ]
    );
    let timeouts: Vec<u64> = browser
        .asked
        .lock()
        .unwrap()
        .iter()
        .map(|asked| asked.timeout_ms)
        .collect();
    assert_eq!(timeouts, [50, 500]);

    let select = json!({ "action": "select", "locator": "a", "values": ["a"] });
    let selected = browser.call(&scope, Tool::Act, select).await;
    assert_eq!(
        success(selected),
        json!({ "selected": ["a"], "toolIcon": icon() })
    );
    let resized = browser
        .call(&scope, Tool::Resize, json!({ "mode": "fill" }))
        .await;
    assert_eq!(
        success(resized),
        json!({ "tabId": "tab_1", "setting": { "_tag": "fill" }, "toolIcon": icon() })
    );
}

#[tokio::test]
async fn what_a_page_evaluates_to_names_no_tab() {
    let scope = scope();
    let browser = Browser::start(&scope, page).await;
    let evaluate = json!({ "tabId": "tab_2", "expression": "x" });
    let evaluated = browser.call(&scope, Tool::Evaluate, evaluate).await;
    assert_eq!(
        success(evaluated),
        json!({ "toolIcon": icon(), "value": { "tabId": "of the page" } })
    );
    let asked = browser.asked();
    assert_eq!(asked[1].0, Operation::Status);
    assert_eq!(asked[1].1.as_deref(), Some("tab_2"));
}

#[tokio::test]
async fn a_dev_server_is_opened_through_its_target() {
    let scope = scope();
    let browser = Browser::start(&scope, page).await;
    let target = json!({ "kind": "environment-port", "port": 5173 });
    let open = json!({ "url": "http://localhost:5173", "target": target, "show": false });
    let opened = browser.call(&scope, Tool::Open, open).await;
    assert_eq!(success(opened), status(&json!("tab_1")));
    let shown = json!({ "show": false, "open": false, "reuseExistingTab": true });
    assert_eq!(
        browser.asked(),
        [
            (Operation::Open, None, shown),
            (
                Operation::Navigate,
                Some("tab_1".to_owned()),
                json!({ "target": target }),
            ),
        ]
    );
}

#[tokio::test]
async fn a_dialog_answers_with_the_status_alone() {
    let scope = scope();
    let browser = Browser::start(&scope, page).await;
    let answered = browser
        .call(&scope, Tool::Dialog, json!({ "accept": true }))
        .await;
    assert_eq!(success(answered), status(&json!("tab_1")));
}

#[tokio::test]
async fn a_refusal_is_told_in_words() {
    let scope = scope();
    let without_tab = |_: &PreviewAutomationRequest| {
        Err(PreviewAutomationResponseError {
            tag: "PreviewAutomationTabNotFoundError".to_owned(),
            message: "internal".to_owned(),
            detail: None,
        })
    };
    let browser = Browser::start(&scope, without_tab).await;
    let refused = browser.call(&scope, Tool::WaitFor, json!({ "text": "a" }));
    assert_eq!(
        message(refused.await),
        "No active preview tab was found for waitFor. Call preview_open first."
    );
    let snapshot = browser.call(&scope, Tool::Snapshot, json!({})).await;
    let ToolOutcome::ContentError { structured, .. } = snapshot else {
        panic!("the snapshot succeeded");
    };
    assert_eq!(
        structured["error"]["_tag"],
        "PreviewAutomationTabNotFoundError"
    );

    let mut incapable = scope.clone();
    incapable.capabilities.remove(&McpCapability::Preview);
    let refused = browser.call(&incapable, Tool::Status, json!({})).await;
    assert!(message(refused).starts_with("MCP credential does not grant the preview capability:"));
    let mut outside = scope.clone();
    outside.thread = None;
    let refused = browser.call(&outside, Tool::Status, json!({})).await;
    assert!(message(refused).starts_with("This tool acts as the calling Ortres thread"));
    // Neither reached the browser.
    assert_eq!(browser.asked().len(), 2);
}

#[tokio::test]
async fn an_answer_without_its_fields_is_a_defect() {
    let scope = scope();
    let browser = Browser::start(&scope, |_| Ok(json!({ "available": true }))).await;
    let outcome = browser.call(&scope, Tool::Status, json!({})).await;
    assert!(matches!(outcome, ToolOutcome::Defect));
}

#[tokio::test]
async fn arguments_the_schema_refuses_reach_no_browser() {
    let scope = scope();
    let browser = Browser::start(&scope, page).await;
    let outcome = browser.call(&scope, Tool::Act, json!({ "action": "click" }));
    assert!(matches!(outcome.await, ToolOutcome::ToNode));
    assert!(browser.asked().is_empty());
}

#[test]
fn only_a_website_has_an_icon() {
    let icon_of = |url: &str| website_icon(&json!({ "url": url }));
    assert!(icon_of("HTTPS://example.com").is_some());
    assert!(icon_of("http://a").is_some());
    assert_eq!(icon_of("about:blank"), None);
    assert_eq!(icon_of(&format!("http://{}", "a".repeat(4_090))), None);
    assert_eq!(website_icon(&json!({ "url": null })), None);
}
