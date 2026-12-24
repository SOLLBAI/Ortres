#![allow(clippy::type_complexity)]

//! `PreviewAutomationBroker.test.ts`, with its line above each case.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Mutex;

use futures::StreamExt;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use super::*;
use crate::mcp::mcp_invocation_context::{McpInvocationScope, McpThreadCaller};
use crate::mcp::preview_automation_broker::{
    PreviewAutomationLiveTab, PreviewAutomationOperation as Operation,
    PreviewAutomationResponseError,
};
use crate::preview::preview_browser_host::PreviewBrowserRootError;

type Broker = Arc<PreviewAutomationBroker>;
type Routed = (String, PreviewAutomationRequest);
type Tag = PreviewAutomationErrorTag;

#[derive(Clone)]
struct Caller {
    scope: McpInvocationScope,
    thread: McpThreadCaller,
}

fn caller(thread_id: &str, provider_session_id: &str) -> Caller {
    Caller {
        scope: McpInvocationScope {
            environment_id: "environment-1".to_owned(),
            capabilities: Default::default(),
            issued_at: 1.0,
            request_namespace: "provider-session-1".to_owned(),
            thread: None,
            client: None,
            linked_environments: None,
            runtime_mode_ceiling: None,
            workflows: false,
            origin: None,
            forge: None,
        },
        thread: McpThreadCaller {
            thread_id: thread_id.to_owned(),
            provider_session_id: provider_session_id.to_owned(),
            provider_instance_id: "codex".to_owned(),
            subagent: false,
        },
    }
}

fn default_caller() -> Caller {
    caller("thread-1", "provider-session-1")
}

struct Call {
    caller: Caller,
    operation: Operation,
    input: Value,
    tab_id: Option<&'static str>,
    timeout_ms: Option<u64>,
    update_current_tab: Option<bool>,
}

fn call(operation: Operation) -> Call {
    Call {
        caller: default_caller(),
        operation,
        input: json!({}),
        tab_id: None,
        timeout_ms: None,
        update_current_tab: None,
    }
}

impl Call {
    fn input(mut self, input: Value) -> Self {
        self.input = input;
        self
    }

    fn tab(mut self, tab_id: &'static str) -> Self {
        self.tab_id = Some(tab_id);
        self
    }

    fn by(mut self, caller: Caller) -> Self {
        self.caller = caller;
        self
    }

    async fn run_with(
        self,
        broker: &Broker,
        on_target_tab: Option<&(dyn Fn(Option<&str>) + Send + Sync)>,
    ) -> Answer {
        broker
            .invoke(PreviewAutomationInvokeInput {
                scope: McpThreadInvocationScope {
                    scope: &self.caller.scope,
                    thread: &self.caller.thread,
                },
                operation: self.operation,
                input: self.input,
                tab_id: self.tab_id.map(str::to_owned),
                timeout_ms: self.timeout_ms,
                update_current_tab: self.update_current_tab,
                on_target_tab,
            })
            .await
    }

    async fn run(self, broker: &Broker) -> Answer {
        self.run_with(broker, None).await
    }

    fn fork(self, broker: &Broker) -> JoinHandle<Answer> {
        let broker = Arc::clone(broker);
        tokio::spawn(async move { self.run(&broker).await })
    }
}

fn host(client_id: &str) -> PreviewAutomationHost {
    PreviewAutomationHost {
        client_id: client_id.to_owned(),
        environment_id: "environment-1".to_owned(),
        supported_operations: None,
    }
}

fn host_supporting(client_id: &str, operations: &[Operation]) -> PreviewAutomationHost {
    PreviewAutomationHost {
        supported_operations: Some(operations.to_vec()),
        ..host(client_id)
    }
}

/// Registers a host, as reading the first event does.
async fn connect(
    broker: &Broker,
    host: PreviewAutomationHost,
    preferred: bool,
) -> (String, PreviewAutomationStream) {
    let mut events = broker.connect(
        host,
        Some(PreviewAutomationConnectOptions {
            preferred: Some(preferred),
        }),
    );
    match events.next().await {
        Some(PreviewAutomationStreamEvent::Connected { connection_id }) => (connection_id, events),
        other => panic!("not announced: {other:?}"),
    }
}

/// Hands every request of the stream to `handle` until the stream ends.
fn serve(
    mut events: PreviewAutomationStream,
    mut handle: impl FnMut(Routed) + Send + 'static,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(event) = events.next().await {
            if let PreviewAutomationStreamEvent::Request {
                connection_id,
                request,
            } = event
            {
                handle((connection_id, request));
            }
        }
    })
}

fn response(client_id: &str, routed: &Routed, result: Value) -> PreviewAutomationResponse {
    PreviewAutomationResponse {
        client_id: client_id.to_owned(),
        connection_id: routed.0.clone(),
        request_id: routed.1.request_id.clone(),
        ok: true,
        result: Some(result),
        error: None,
    }
}

fn failure(
    client_id: &str,
    routed: &Routed,
    error: Option<(&str, &str, Option<Value>)>,
) -> PreviewAutomationResponse {
    PreviewAutomationResponse {
        ok: false,
        result: None,
        error: error.map(|(tag, message, detail)| PreviewAutomationResponseError {
            tag: tag.to_owned(),
            message: message.to_owned(),
            detail,
        }),
        ..response(client_id, routed, Value::Null)
    }
}

/// A host that answers every request with `result`.
async fn answering(broker: &Broker, host: PreviewAutomationHost, result: &'static str) -> String {
    let client_id = host.client_id.clone();
    let (connection_id, events) = connect(broker, host, false).await;
    let broker = Arc::clone(broker);
    serve(events, move |routed| {
        broker.respond(response(&client_id, &routed, json!(result)));
    });
    connection_id
}

type Log = Arc<Mutex<Vec<PreviewAutomationRequest>>>;

fn logged(log: &Log) -> Vec<PreviewAutomationRequest> {
    log.lock().expect("log").clone()
}

fn last_tab(log: &Log) -> Option<String> {
    logged(log).last().expect("a request").tab_id.clone()
}

fn focus(
    client_id: &str,
    connection_id: &str,
    focused: bool,
    live_tabs: Option<&[(&str, &str, Option<bool>)]>,
) -> PreviewAutomationHostFocus {
    PreviewAutomationHostFocus {
        client_id: client_id.to_owned(),
        environment_id: "environment-1".to_owned(),
        connection_id: connection_id.to_owned(),
        focused,
        live_tabs: live_tabs.map(|tabs| {
            tabs.iter()
                .map(|(thread_id, tab_id, visible)| PreviewAutomationLiveTab {
                    thread_id: (*thread_id).to_owned(),
                    tab_id: (*tab_id).to_owned(),
                    visible: *visible,
                })
                .collect()
        }),
    }
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), future)
        .await
        .expect("the test hangs")
}

fn tag_of(answer: Answer) -> Tag {
    answer.expect_err("an error").tag
}

// PreviewAutomationBroker.test.ts:68
#[tokio::test]
async fn atomically_registers_a_connected_host_and_correlates_its_response() {
    let broker = make();
    let (_, events) = connect(&broker, host("client-1"), false).await;
    let responder = Arc::clone(&broker);
    serve(events, move |routed| {
        responder.respond(response("client-1", &routed, json!({ "available": true })));
    });
    let result = within(call(Operation::Open).run(&broker)).await;
    assert_eq!(result, Ok(json!({ "available": true })));
}

// PreviewAutomationBroker.test.ts:92
#[tokio::test]
async fn targets_multiple_tabs_explicitly_while_retaining_a_default_tab() {
    let broker = make();
    let log = Log::default();
    let (_, events) = connect(&broker, host("client-1"), false).await;
    let (responder, seen) = (Arc::clone(&broker), Arc::clone(&log));
    let mut opened = ["tab-web-app", "tab-ios-simulator"].into_iter();
    serve(events, move |routed| {
        seen.lock().expect("log").push(routed.1.clone());
        let result = if routed.1.operation == Operation::Open {
            json!({ "available": true, "tabId": opened.next() })
        } else {
            json!({ "url": "http://localhost:3200" })
        };
        responder.respond(response("client-1", &routed, result));
    });
    let open = || call(Operation::Open).input(json!({ "reuseExistingTab": false }));
    for next in [
        open(),
        open(),
        call(Operation::Snapshot),
        call(Operation::Snapshot).tab("tab-web-app"),
        call(Operation::Snapshot),
    ] {
        within(next.run(&broker)).await.expect("answered");
    }
    let routed = logged(&log);
    let tabs: Vec<Option<&str>> = routed.iter().map(|r| r.tab_id.as_deref()).collect();
    assert_eq!(
        tabs,
        [
            None,
            Some("tab-web-app"),
            Some("tab-ios-simulator"),
            Some("tab-web-app"),
            Some("tab-web-app"),
        ]
    );
    assert_eq!(routed[2].tab_id_explicit, Some(false));
    assert_eq!(routed[3].tab_id_explicit, Some(true));
}

// PreviewAutomationBroker.test.ts:139
#[tokio::test]
async fn keeps_an_older_target_stable_while_a_newer_explicit_tab_responds() {
    for implicit in [true, false] {
        let broker = make();
        let log = Log::default();
        let release = Arc::new(Notify::new());
        let reached = Arc::new(Notify::new());
        let (_, events) = connect(&broker, host("client-1"), false).await;
        let (responder, seen) = (Arc::clone(&broker), Arc::clone(&log));
        let (release_older, older_reached) = (Arc::clone(&release), Arc::clone(&reached));
        serve(events, move |routed| {
            seen.lock().expect("log").push(routed.1.clone());
            let broker = Arc::clone(&responder);
            let release = Arc::clone(&release_older);
            let held = routed.1.tab_id.as_deref() == Some("tab-older-request")
                && routed.1.operation == Operation::Snapshot;
            if held {
                older_reached.notify_one();
            }
            tokio::spawn(async move {
                if held {
                    release.notified().await;
                }
                let newer = routed.1.tab_id.as_deref() == Some("tab-newer-request");
                broker.respond(response(
                    "client-1",
                    &routed,
                    json!({ "url": "http://localhost:3200" }),
                ));
                if newer {
                    release.notify_one();
                }
            });
        });
        within(
            call(Operation::Status)
                .tab("tab-older-request")
                .run(&broker),
        )
        .await
        .expect("status");
        let captured = Arc::new(Mutex::new(None));
        let older = {
            let broker = Arc::clone(&broker);
            let captured = Arc::clone(&captured);
            tokio::spawn(async move {
                let mut request = call(Operation::Snapshot);
                if !implicit {
                    request = request.tab("tab-older-request");
                }
                let on_target_tab = move |tab: Option<&str>| {
                    *captured.lock().expect("captured") = tab.map(str::to_owned);
                };
                request.run_with(&broker, Some(&on_target_tab)).await
            })
        };
        within(reached.notified()).await;
        let newer = call(Operation::Snapshot)
            .tab("tab-newer-request")
            .fork(&broker);
        within(newer).await.expect("newer task").expect("newer");
        within(older).await.expect("older task").expect("older");
        let mut background = call(Operation::Status).tab("tab-older-request");
        background.update_current_tab = Some(false);
        within(background.run(&broker)).await.expect("background");
        within(call(Operation::Snapshot).run(&broker))
            .await
            .expect("snapshot");

        assert_eq!(last_tab(&log).as_deref(), Some("tab-newer-request"));
        assert_eq!(
            captured.lock().expect("captured").as_deref(),
            Some("tab-older-request")
        );
    }
}

// PreviewAutomationBroker.test.ts:208
#[tokio::test]
async fn does_not_let_a_no_tab_response_suppress_an_earlier_tab_decision() {
    let broker = make();
    let log = Log::default();
    let release = Arc::new(Notify::new());
    let reached = Arc::new(Notify::new());
    let (_, events) = connect(&broker, host("client-1"), false).await;
    let (responder, seen) = (Arc::clone(&broker), Arc::clone(&log));
    let (release_open, older_reached) = (Arc::clone(&release), Arc::clone(&reached));
    serve(events, move |routed| {
        seen.lock().expect("log").push(routed.1.clone());
        let broker = Arc::clone(&responder);
        let release = Arc::clone(&release_open);
        let marker = routed.1.input["marker"].as_str().map(str::to_owned);
        if marker.as_deref() == Some("older") {
            older_reached.notify_one();
        }
        tokio::spawn(async move {
            if marker.as_deref() == Some("older") {
                release.notified().await;
            }
            let result = if routed.1.operation == Operation::Open {
                let tab = if marker.as_deref() == Some("older") {
                    "tab-opened-late"
                } else {
                    "tab-initial"
                };
                json!({ "available": true, "tabId": tab })
            } else {
                json!({ "url": "http://localhost:3200" })
            };
            broker.respond(response("client-1", &routed, result));
            if marker.as_deref() == Some("newer") {
                release.notify_one();
            }
        });
    });
    within(call(Operation::Open).run(&broker))
        .await
        .expect("open");
    let older = call(Operation::Open)
        .input(json!({ "marker": "older", "reuseExistingTab": false }))
        .fork(&broker);
    within(reached.notified()).await;
    let newer = call(Operation::Snapshot)
        .input(json!({ "marker": "newer" }))
        .fork(&broker);
    within(newer).await.expect("newer task").expect("newer");
    within(older).await.expect("older task").expect("older");
    within(call(Operation::Snapshot).run(&broker))
        .await
        .expect("snapshot");

    assert_eq!(last_tab(&log).as_deref(), Some("tab-opened-late"));
}

// PreviewAutomationBroker.test.ts:266
#[tokio::test]
async fn announces_a_live_replacement_stream_before_delivering_requests() {
    let broker = make();
    let mut events = broker.connect(host("client-1"), None);
    let (announced, on_announced) = oneshot::channel();
    let responder = Arc::clone(&broker);
    let consumer = tokio::spawn(async move {
        let mut types = Vec::new();
        let first = events.next().await;
        assert!(matches!(
            first,
            Some(PreviewAutomationStreamEvent::Connected { .. })
        ));
        types.push("connected");
        let _ = announced.send(());
        match events.next().await {
            Some(PreviewAutomationStreamEvent::Request {
                connection_id,
                request,
            }) => {
                types.push("request");
                responder.respond(response(
                    "client-1",
                    &(connection_id, request),
                    json!("ready"),
                ));
            }
            other => panic!("not a request: {other:?}"),
        }
        types
    });
    within(on_announced).await.expect("announced");
    let result = within(call(Operation::Status).run(&broker)).await;
    let types = within(consumer).await.expect("consumer");

    assert_eq!(types, ["connected", "request"]);
    assert_eq!(result, Ok(json!("ready")));
}

// PreviewAutomationBroker.test.ts:298
#[tokio::test]
async fn preserves_server_browser_failure_guidance() {
    let refused = "page.goto: net::ERR_CONNECTION_REFUSED at http://localhost:4719/";
    let root = PreviewBrowserRootError.message();
    for (client_id, shown, message) in [
        (SERVER_BROWSER_AUTOMATION_CLIENT_ID, true, refused),
        ("client-1", false, refused),
        (SERVER_BROWSER_AUTOMATION_CLIENT_ID, true, root.as_str()),
    ] {
        let broker = make();
        let (_, events) = connect(&broker, host(client_id), false).await;
        let responder = Arc::clone(&broker);
        let answer = message.to_owned();
        serve(events, move |routed| {
            responder.respond(failure(
                client_id,
                &routed,
                Some(("PreviewAutomationExecutionError", &answer, None)),
            ));
        });
        let error = within(call(Operation::Open).run(&broker))
            .await
            .expect_err("refused");
        assert_eq!(error.tag, Tag::PreviewAutomationExecutionError);
        assert_eq!(error.message().contains(message), shown);
    }
}

// PreviewAutomationBroker.test.ts:339
#[tokio::test]
async fn names_the_click_target_that_matched_nothing_when_the_server_browser_times_out() {
    let broker = make();
    let client_id = SERVER_BROWSER_AUTOMATION_CLIENT_ID;
    let (_, events) = connect(&broker, host(client_id), false).await;
    let responder = Arc::clone(&broker);
    serve(events, move |routed| {
        responder.respond(failure(
            client_id,
            &routed,
            Some((
                "PreviewAutomationTimeoutError",
                "No element matches the target.",
                Some(json!({ "reason": "No element matches \".definitely-no-such-t3-target\"." })),
            )),
        ));
    });
    let request = call(Operation::Click)
        .input(json!({ "selector": ".definitely-no-such-t3-target", "timeoutMs": 15_000 }));
    let error = within(request.run(&broker)).await.expect_err("timed out");

    assert_eq!(error.tag, Tag::PreviewAutomationTimeoutError);
    assert_eq!(
        error.message(),
        "Preview automation click timed out after 15000ms. No element matches \".definitely-no-such-t3-target\"."
    );
}

// PreviewAutomationBroker.test.ts:375
#[tokio::test]
async fn distinguishes_malformed_remote_failures() {
    let broker = make();
    let (_, events) = connect(&broker, host("client-1"), false).await;
    let responder = Arc::clone(&broker);
    serve(events, move |routed| {
        responder.respond(failure("client-1", &routed, None));
    });
    let mut request = call(Operation::Status);
    request.timeout_ms = Some(2_000);
    let error = within(request.run(&broker)).await.expect_err("malformed");

    let mut fields = serde_json::to_value(&error).expect("error");
    fields
        .as_object_mut()
        .expect("fields")
        .remove("connectionId");
    assert_eq!(
        fields,
        json!({
            "_tag": "PreviewAutomationMalformedResponseError",
            "operation": "status",
            "environmentId": "environment-1",
            "threadId": "thread-1",
            "providerSessionId": "provider-session-1",
            "providerInstanceId": "codex",
            "clientId": "client-1",
            "requestId": "preview-0",
            "timeoutMs": 2_000,
        })
    );
}

// PreviewAutomationBroker.test.ts:410
#[tokio::test]
async fn reports_the_capture_deadline_and_pending_stage_instead_of_the_request_timeout() {
    let broker = make();
    let (_, events) = connect(&broker, host("client-1"), false).await;
    let responder = Arc::clone(&broker);
    serve(events, move |routed| {
        responder.respond(failure(
            "client-1",
            &routed,
            Some((
                "PreviewAutomationTimeoutError",
                "Snapshot capture did not complete.",
                Some(json!({ "timeoutMs": 10_000, "pendingStages": ["screenshot"] })),
            )),
        ));
    });
    let error = within(call(Operation::Snapshot).run(&broker))
        .await
        .expect_err("timed out");

    let fields = serde_json::to_value(&error).expect("error");
    assert_eq!(fields["timeoutMs"], 10_000);
    assert_eq!(fields["pendingStages"], json!(["screenshot"]));
    assert_eq!(
        error.message(),
        "Preview automation snapshot timed out after 10000ms. Waiting for: screenshot."
    );
}

// PreviewAutomationBroker.test.ts:447
#[tokio::test]
async fn does_not_create_host_state_from_focus_updates_without_a_live_stream() {
    let broker = make();
    broker.focus_host(focus("client-1", "connection-missing", true, None));
    assert_eq!(
        tag_of(within(call(Operation::Status).run(&broker)).await),
        Tag::PreviewAutomationNoAvailableHostError
    );
}

// PreviewAutomationBroker.test.ts:464
#[tokio::test]
async fn removes_host_availability_when_the_request_stream_disconnects() {
    let broker = make();
    let mut events = broker.connect(host("client-1"), None);
    assert_eq!(
        tag_of(within(call(Operation::Status).run(&broker)).await),
        Tag::PreviewAutomationNoAvailableHostError
    );
    within(events.next()).await.expect("connected");
    drop(events);
    assert_eq!(
        tag_of(within(call(Operation::Status).run(&broker)).await),
        Tag::PreviewAutomationNoAvailableHostError
    );
}

// PreviewAutomationBroker.test.ts:485
#[tokio::test]
async fn routes_requests_for_background_threads_through_an_environment_level_host() {
    let broker = make();
    let log = Log::default();
    let (_, events) = connect(&broker, host("client-1"), false).await;
    let (responder, seen) = (Arc::clone(&broker), Arc::clone(&log));
    serve(events, move |routed| {
        seen.lock().expect("log").push(routed.1.clone());
        responder.respond(response("client-1", &routed, json!("background")));
    });
    let request =
        call(Operation::Status).by(caller("thread-background", "provider-session-background"));
    assert_eq!(within(request.run(&broker)).await, Ok(json!("background")));
    assert_eq!(logged(&log)[0].thread_id, "thread-background");
}

// PreviewAutomationBroker.test.ts:519
#[tokio::test]
async fn never_routes_a_provider_session_to_a_host_from_another_environment() {
    let broker = make();
    answering(&broker, host("client-matching"), "matching").await;
    let foreign = PreviewAutomationHost {
        environment_id: "environment-foreign".to_owned(),
        ..host("client-foreign")
    };
    answering(&broker, foreign, "foreign").await;
    assert_eq!(
        within(call(Operation::Status).run(&broker)).await,
        Ok(json!("matching"))
    );
}

// PreviewAutomationBroker.test.ts:555
#[tokio::test]
async fn pins_a_provider_session_to_its_initial_host_despite_later_focus_changes() {
    let broker = make();
    let first = answering(&broker, host("client-first"), "first").await;
    let second = answering(&broker, host("client-second"), "second").await;
    let status = |session: &str| call(Operation::Status).by(caller("thread-1", session));

    broker.focus_host(focus(
        "client-first",
        "connection-stale",
        true,
        Some(&[("thread-1", "stale-tab", None)]),
    ));
    let answer = within(call(Operation::Status).run(&broker)).await;
    assert_eq!(answer, Ok(json!("second")));
    broker.focus_host(focus("client-first", &first, true, None));

    let pinned = within(status("provider-session-first-pinned").run(&broker)).await;
    assert_eq!(pinned, Ok(json!("first")));
    broker.focus_host(focus("client-second", &second, true, None));
    let pinned = within(status("provider-session-first-pinned").run(&broker)).await;
    assert_eq!(pinned, Ok(json!("first")));
    let other = within(status("provider-session-second-pinned").run(&broker)).await;
    assert_eq!(other, Ok(json!("second")));
}

// PreviewAutomationBroker.test.ts:636
#[tokio::test]
async fn prefers_the_live_tab_owner_for_new_sessions_without_moving_existing_leases() {
    let broker = make();
    let mut connections = HashMap::new();
    for client_id in ["owner", "other"] {
        let connection = answering(&broker, host(client_id), client_id).await;
        connections.insert(client_id, connection);
    }
    broker.focus_host(focus(
        "owner",
        &connections["owner"],
        false,
        Some(&[("thread-1", "signed-in", Some(true))]),
    ));
    broker.focus_host(focus(
        "other",
        &connections["other"],
        true,
        Some(&[
            ("thread-1", "signed-in", Some(false)),
            ("another-thread", "different-tab", Some(true)),
        ]),
    ));
    let evaluate = |session: &str| call(Operation::Evaluate).by(caller("thread-1", session));
    let owner = Ok(json!("owner"));
    let other = Ok(json!("other"));

    assert_eq!(within(call(Operation::Evaluate).run(&broker)).await, owner);
    let explicit = call(Operation::Snapshot)
        .by(caller("thread-1", "explicit-owner"))
        .tab("signed-in");
    assert_eq!(within(explicit.run(&broker)).await, owner);
    let elsewhere = evaluate("other-tab").tab("different-tab");
    assert_eq!(within(elsewhere.run(&broker)).await, other);

    broker.focus_host(focus("owner", &connections["owner"], false, Some(&[])));
    assert_eq!(within(call(Operation::Evaluate).run(&broker)).await, owner);
    let closed = evaluate("after-tab-closed");
    assert_eq!(within(closed.run(&broker)).await, other);
}

// PreviewAutomationBroker.test.ts:728
#[tokio::test]
async fn routes_resize_to_a_capable_host_instead_of_a_newer_legacy_connection() {
    let broker = make();
    let capable = host_supporting("client-capable", &[Operation::Resize]);
    answering(&broker, capable, "capable").await;
    answering(&broker, host("client-legacy"), "legacy").await;
    let resize = call(Operation::Resize).input(json!({ "mode": "fill" }));
    assert_eq!(within(resize.run(&broker)).await, Ok(json!("capable")));
}

// PreviewAutomationBroker.test.ts:766
#[tokio::test]
async fn does_not_move_a_live_legacy_assignment_to_another_runtime_for_resize() {
    let broker = make();
    answering(&broker, host("client-legacy"), "legacy").await;
    let status = || call(Operation::Status).run(&broker);
    assert_eq!(within(status()).await, Ok(json!("legacy")));
    let capable = host_supporting("client-capable", &[Operation::Resize]);
    answering(&broker, capable, "capable").await;
    let resize = call(Operation::Resize).input(json!({ "mode": "fill" }));
    assert_eq!(
        tag_of(within(resize.run(&broker)).await),
        Tag::PreviewAutomationNoAvailableHostError
    );
    assert_eq!(within(status()).await, Ok(json!("legacy")));
}

// PreviewAutomationBroker.test.ts:810
#[tokio::test]
async fn ignores_stale_focus_updates_for_a_different_environment() {
    let broker = make();
    let first = answering(&broker, host("client-first"), "first").await;
    answering(&broker, host("client-second"), "second").await;
    broker.focus_host(PreviewAutomationHostFocus {
        environment_id: "environment-stale".to_owned(),
        ..focus("client-first", &first, true, None)
    });
    assert_eq!(
        within(call(Operation::Status).run(&broker)).await,
        Ok(json!("second"))
    );
}

// PreviewAutomationBroker.test.ts:855
#[tokio::test]
async fn fails_over_a_pinned_provider_session_only_after_its_host_disconnects() {
    let broker = make();
    let log = Log::default();
    let (first, first_events) = connect(&broker, host("client-first"), false).await;
    let (_, second_events) = connect(&broker, host("client-second"), false).await;
    let responder = Arc::clone(&broker);
    let first_consumer = serve(first_events, move |routed| {
        let result = if routed.1.operation == Operation::Open {
            json!({ "host": "first", "tabId": "tab-on-first-host" })
        } else {
            json!("first")
        };
        responder.respond(response("client-first", &routed, result));
    });
    let (responder, seen) = (Arc::clone(&broker), Arc::clone(&log));
    serve(second_events, move |routed| {
        seen.lock().expect("log").push(routed.1.clone());
        responder.respond(response("client-second", &routed, json!("second")));
    });
    broker.focus_host(focus(
        "client-first",
        &first,
        true,
        Some(&[("thread-1", "tab-on-first-host", None)]),
    ));
    assert_eq!(
        within(call(Operation::Open).run(&broker)).await,
        Ok(json!({ "host": "first", "tabId": "tab-on-first-host" }))
    );

    first_consumer.abort();
    let _ = within(first_consumer).await;

    assert_eq!(
        within(call(Operation::Status).run(&broker)).await,
        Ok(json!("second"))
    );
    assert_eq!(last_tab(&log), None);
}

// PreviewAutomationBroker.test.ts:912
#[tokio::test]
async fn keeps_a_replacement_stream_authoritative_when_the_old_stream_finalizes() {
    let broker = make();
    let (first, first_events) = connect(&broker, host("client-1"), false).await;
    let drained = serve(first_events, |_| {});
    let replacement = answering(&broker, host("client-1"), "replacement").await;
    within(drained).await.expect("the replaced stream ends");

    assert!(replacement != first);
    assert_eq!(
        within(call(Operation::Status).run(&broker)).await,
        Ok(json!("replacement"))
    );
}

// PreviewAutomationBroker.test.ts:944
#[tokio::test]
async fn does_not_carry_a_tab_id_across_a_replacement_automation_stream() {
    let broker = make();
    let (_, events) = connect(&broker, host("client-1"), false).await;
    let responder = Arc::clone(&broker);
    serve(events, move |routed| {
        let result = if routed.1.operation == Operation::Open {
            json!({ "host": "first", "tabId": "tab-first-webcontents" })
        } else {
            json!({ "host": "first" })
        };
        responder.respond(response("client-1", &routed, result));
    });
    assert_eq!(
        within(call(Operation::Open).run(&broker)).await,
        Ok(json!({ "host": "first", "tabId": "tab-first-webcontents" }))
    );

    let log = Log::default();
    let (_, events) = connect(&broker, host("client-1"), false).await;
    let (responder, seen) = (Arc::clone(&broker), Arc::clone(&log));
    serve(events, move |routed| {
        seen.lock().expect("log").push(routed.1.clone());
        responder.respond(response("client-1", &routed, json!("replacement")));
    });

    assert_eq!(
        within(call(Operation::Status).run(&broker)).await,
        Ok(json!("replacement"))
    );
    assert_eq!(last_tab(&log), None);
}

// PreviewAutomationBroker.test.ts:992
#[tokio::test]
async fn fails_requests_assigned_to_the_stream_that_is_replaced() {
    let broker = make();
    let delivered = Arc::new(Notify::new());
    let (_, events) = connect(&broker, host("client-1"), false).await;
    let notify = Arc::clone(&delivered);
    serve(events, move |_| notify.notify_one());
    let pending = call(Operation::Status).fork(&broker);
    within(delivered.notified()).await;

    let (_, replacement) = connect(&broker, host("client-1"), false).await;
    serve(replacement, |_| {});

    let error = within(pending).await.expect("task").expect_err("replaced");
    let mut fields = serde_json::to_value(&error).expect("error");
    fields
        .as_object_mut()
        .expect("fields")
        .remove("connectionId");
    assert_eq!(
        fields,
        json!({
            "_tag": "PreviewAutomationClientDisconnectedError",
            "operation": "status",
            "environmentId": "environment-1",
            "threadId": "thread-1",
            "providerSessionId": "provider-session-1",
            "providerInstanceId": "codex",
            "clientId": "client-1",
            "requestId": "preview-0",
            "timeoutMs": 15_000,
        })
    );
}

/// A clock that only moves when told to.
fn manual_clock() -> (watch::Sender<Duration>, Sleep) {
    let (now, _) = watch::channel(Duration::ZERO);
    let clock = now.clone();
    let sleep: Sleep = Arc::new(move |duration| {
        let mut now = clock.subscribe();
        let deadline = *now.borrow() + duration;
        async move {
            let _ = now.wait_for(|now| *now >= deadline).await;
        }
        .boxed()
    });
    (now, sleep)
}

// PreviewAutomationBroker.test.ts:1025
#[tokio::test]
async fn keeps_another_threads_request_alive_when_one_times_out_on_the_server_browser() {
    let (clock, sleep) = manual_clock();
    let broker = make_with_sleep(sleep);
    let client_id = SERVER_BROWSER_AUTOMATION_CLIENT_ID;
    let (delivered, mut deliveries) = mpsc::unbounded_channel();
    let (_, events) = connect(&broker, host(client_id), true).await;
    serve(events, move |routed| {
        let _ = delivered.send(routed);
    });
    let mut waiting = call(Operation::WaitFor).by(caller("thread-2", "provider-session-2"));
    waiting.timeout_ms = Some(40_000);
    let other_wait = waiting.fork(&broker);
    let other_request = within(deliveries.recv()).await.expect("delivered");
    // The browser never answers this one.
    let stalled = call(Operation::Evaluate).fork(&broker);
    within(deliveries.recv()).await.expect("delivered");

    clock.send_modify(|now| *now += Duration::from_secs(16));
    assert_eq!(
        tag_of(within(stalled).await.expect("task")),
        Tag::PreviewAutomationTimeoutError
    );

    broker.respond(response(client_id, &other_request, json!("ready")));
    assert_eq!(within(other_wait).await.expect("task"), Ok(json!("ready")));
}

#[tokio::test]
async fn a_host_that_lets_a_request_time_out_is_disconnected() {
    let (clock, sleep) = manual_clock();
    let broker = make_with_sleep(sleep);
    let (delivered, mut deliveries) = mpsc::unbounded_channel();
    let (_, events) = connect(&broker, host("client-1"), false).await;
    let consumer = serve(events, move |routed| {
        let _ = delivered.send(routed);
    });
    let stalled = call(Operation::Evaluate).fork(&broker);
    within(deliveries.recv()).await.expect("delivered");

    clock.send_modify(|now| *now += Duration::from_secs(16));
    assert_eq!(
        tag_of(within(stalled).await.expect("task")),
        Tag::PreviewAutomationTimeoutError
    );
    within(consumer).await.expect("the evicted stream ends");
    assert_eq!(
        tag_of(within(call(Operation::Status).run(&broker)).await),
        Tag::PreviewAutomationNoAvailableHostError
    );
}

// PreviewAutomationBroker.test.ts:1074
#[tokio::test]
async fn accepts_responses_only_from_the_host_that_received_the_request() {
    let broker = make();
    let (_, events) = connect(&broker, host("client-1"), false).await;
    let responder = Arc::clone(&broker);
    serve(events, move |routed| {
        responder.respond(response("client-foreign", &routed, json!("foreign")));
        responder.respond(PreviewAutomationResponse {
            connection_id: "connection-stale".to_owned(),
            ..response("client-1", &routed, json!("stale"))
        });
        responder.respond(response("client-1", &routed, json!("owner")));
    });
    assert_eq!(
        within(call(Operation::Status).run(&broker)).await,
        Ok(json!("owner"))
    );
}

// PreviewAutomationBroker.test.ts:1111
#[tokio::test]
async fn keeps_each_threads_current_tab_when_threads_share_a_provider_session() {
    let broker = make();
    let log = Log::default();
    let (_, events) = connect(&broker, host("client-1"), true).await;
    let (responder, seen) = (Arc::clone(&broker), Arc::clone(&log));
    serve(events, move |routed| {
        seen.lock().expect("log").push(routed.1.clone());
        let tab = routed
            .1
            .tab_id
            .clone()
            .unwrap_or_else(|| format!("tab-{}", routed.1.thread_id));
        responder.respond(response("client-1", &routed, json!({ "tabId": tab })));
    });
    // Codex runs every thread of an instance in one provider session.
    let other = || caller("thread-2", "provider-session-1");
    for next in [
        call(Operation::Open),
        call(Operation::Snapshot).by(other()),
        call(Operation::Snapshot),
        call(Operation::Snapshot).by(other()),
    ] {
        within(next.run(&broker)).await.expect("answered");
    }
    let routed = logged(&log);
    let targets: Vec<(&str, Option<&str>)> = routed
        .iter()
        .map(|r| (r.thread_id.as_str(), r.tab_id.as_deref()))
        .collect();
    assert_eq!(
        targets,
        [
            ("thread-1", None),
            ("thread-2", None),
            ("thread-1", Some("tab-thread-1")),
            ("thread-2", Some("tab-thread-2")),
        ]
    );
    assert!(routed[0].agent_session_id != routed[1].agent_session_id);
}

type Tabs = Arc<Mutex<Vec<String>>>;

/// `connectTabHost`: a host that keeps its open tabs.
async fn connect_tab_host(broker: &Broker) -> (Log, Tabs) {
    let log = Log::default();
    let tabs = Tabs::default();
    let operations = [Operation::Open, Operation::Snapshot, Operation::Close];
    let (_, events) = connect(broker, host_supporting("client-1", &operations), false).await;
    let (responder, seen, open) = (Arc::clone(broker), Arc::clone(&log), Arc::clone(&tabs));
    serve(events, move |routed| {
        let mut seen = seen.lock().expect("log");
        seen.push(routed.1.clone());
        let mut open = open.lock().expect("tabs");
        if routed.1.operation == Operation::Open {
            let tab = format!("tab-{}", seen.len());
            open.push(tab.clone());
            responder.respond(response("client-1", &routed, json!({ "tabId": tab })));
            return;
        }
        let tab = routed.1.tab_id.clone().or_else(|| open.last().cloned());
        let Some(tab) = tab.filter(|tab| open.contains(tab)) else {
            responder.respond(failure(
                "client-1",
                &routed,
                Some(("PreviewAutomationTabNotFoundError", "No tab.", None)),
            ));
            return;
        };
        if routed.1.operation == Operation::Close {
            open.retain(|open| *open != tab);
        }
        responder.respond(response("client-1", &routed, json!({})));
    });
    (log, tabs)
}

/// `openTwoTabs`.
async fn open_two_tabs(broker: &Broker) -> [String; 2] {
    let mut opened = Vec::new();
    for input in [json!({}), json!({ "reuseExistingTab": false })] {
        let answer = within(call(Operation::Open).input(input).run(broker))
            .await
            .expect("open");
        opened.push(answer["tabId"].as_str().expect("tab").to_owned());
    }
    opened.try_into().expect("two tabs")
}

/// `tab` borrows for the whole process, as `Call::tab` needs.
fn leaked(tab: &str) -> &'static str {
    Box::leak(tab.to_owned().into_boxed_str())
}

// PreviewAutomationBroker.test.ts:1197
#[tokio::test]
async fn forgets_a_current_tab_that_closed_elsewhere_instead_of_naming_it() {
    let broker = make();
    let (log, tabs) = connect_tab_host(&broker).await;
    within(call(Operation::Open).run(&broker))
        .await
        .expect("open");
    tabs.lock().expect("tabs").clear();

    let error = within(call(Operation::Snapshot).run(&broker))
        .await
        .expect_err("closed");
    let _ = within(call(Operation::Snapshot).run(&broker)).await;

    assert_eq!(
        error.message(),
        "No active preview tab was found for snapshot. Call preview_open first."
    );
    assert_eq!(last_tab(&log), None);
}

// PreviewAutomationBroker.test.ts:1218
#[tokio::test]
async fn closing_the_current_tab_leaves_implicit_calls_to_the_remaining_tab() {
    let broker = make();
    let (log, _) = connect_tab_host(&broker).await;
    let [_, second] = open_two_tabs(&broker).await;
    let close = call(Operation::Close).tab(leaked(&second));
    within(close.run(&broker)).await.expect("close");
    within(call(Operation::Snapshot).run(&broker))
        .await
        .expect("snapshot");
    assert_eq!(last_tab(&log), None);
}

// PreviewAutomationBroker.test.ts:1233
#[tokio::test]
async fn closing_another_tab_keeps_the_current_tab() {
    let broker = make();
    let (log, _) = connect_tab_host(&broker).await;
    let [first, second] = open_two_tabs(&broker).await;
    let close = call(Operation::Close).tab(leaked(&first));
    within(close.run(&broker)).await.expect("close");
    within(call(Operation::Snapshot).run(&broker))
        .await
        .expect("snapshot");
    assert_eq!(last_tab(&log), Some(second));
}

// PreviewAutomationBroker.test.ts:1248
#[tokio::test]
async fn a_late_tab_not_found_reply_keeps_a_tab_another_call_made_current() {
    let broker = make();
    let release_explicit = Arc::new(Notify::new());
    let release_implicit = Arc::new(Notify::new());
    let explicit_seen = Arc::new(Notify::new());
    let implicit_seen = Arc::new(Notify::new());
    let (_, events) = connect(&broker, host("client-1"), false).await;
    let responder = Arc::clone(&broker);
    let gates = (
        Arc::clone(&release_explicit),
        Arc::clone(&release_implicit),
        Arc::clone(&explicit_seen),
        Arc::clone(&implicit_seen),
    );
    serve(events, move |routed| {
        let broker = Arc::clone(&responder);
        let (release_explicit, release_implicit, explicit_seen, implicit_seen) = gates.clone();
        tokio::spawn(async move {
            match routed.1.input["marker"].as_str() {
                Some("explicit") => {
                    explicit_seen.notify_one();
                    release_explicit.notified().await;
                    broker.respond(response("client-1", &routed, json!({ "url": "tab-b" })));
                }
                Some("implicit") => {
                    implicit_seen.notify_one();
                    release_implicit.notified().await;
                    broker.respond(failure(
                        "client-1",
                        &routed,
                        Some(("PreviewAutomationTabNotFoundError", "Tab A closed.", None)),
                    ));
                }
                _ => {
                    let url = routed.1.tab_id.clone();
                    let url = url.unwrap_or_else(|| "host-default".to_owned());
                    broker.respond(response("client-1", &routed, json!({ "url": url })));
                }
            }
        });
    });
    within(call(Operation::Snapshot).tab("tab-a").run(&broker))
        .await
        .expect("snapshot");
    let explicit = call(Operation::Snapshot)
        .input(json!({ "marker": "explicit" }))
        .tab("tab-b")
        .fork(&broker);
    within(explicit_seen.notified()).await;
    let implicit = call(Operation::Snapshot)
        .input(json!({ "marker": "implicit" }))
        .fork(&broker);
    within(implicit_seen.notified()).await;
    release_explicit.notify_one();
    within(explicit).await.expect("task").expect("explicit");
    release_implicit.notify_one();
    within(implicit).await.expect("task").expect_err("implicit");

    let result = within(call(Operation::Snapshot).run(&broker))
        .await
        .expect("snapshot");
    assert_eq!(result["url"], "tab-b");
}
