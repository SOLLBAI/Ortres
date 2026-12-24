#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{
    AcpConnectionClient, decode_ext_notification_registration, decode_ext_request_registration,
};
use crate::acp_client::tests::{
    Mock, Seen, allow, answering, connect, diff_update, exchange, initialize, recording, seen,
    success, update, v2_agent,
};
use crate::acp_connection::tests::{Peer, within};
use crate::acp_connection::{AcpConnectionOptions, AcpIncomingNotification};
use crate::server_acp_session_router::{
    AcpClient, AcpError, AcpRequestContext, Notify, RequestHandler,
};

/// Passes each notification on to the receiver.
fn channel() -> (Notify, mpsc::UnboundedReceiver<Value>) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let handler: Notify = Arc::new(move |value| {
        let _ = sender.send(value);
        Box::pin(std::future::ready(Ok(())))
    });
    (handler, receiver)
}

fn request(id: impl Into<Value>, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.into(), "method": method, "params": params })
}

/// Keeps the context and the payload of every request, and answers `response`.
fn observing(
    contexts: &Seen<AcpRequestContext>,
    payloads: &Seen<Value>,
    response: Value,
) -> RequestHandler {
    let contexts = Arc::clone(contexts);
    let payloads = Arc::clone(payloads);
    Arc::new(move |payload, context| {
        contexts.lock().unwrap().push(context);
        payloads.lock().unwrap().push(payload);
        Box::pin(std::future::ready(Ok(response.clone())))
    })
}

fn text_member(payload: Value, key: &str) -> Result<String, String> {
    payload[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{key}: wrong type"))
}

struct Typed {
    contexts: Seen<AcpRequestContext>,
    requests: Seen<Value>,
    notifications: Seen<Value>,
}

/// The handlers the tests with the mock peer register.
fn handle_mock_requests(client: &AcpConnectionClient) -> Typed {
    let typed = Typed {
        contexts: Seen::default(),
        requests: Seen::default(),
        notifications: Seen::default(),
    };
    let core = Seen::default();
    client.handle_request_permission(observing(&typed.contexts, &core, allow()));
    let accept = json!({ "action": "accept", "content": { "approved": true } });
    client.handle_elicitation(observing(&typed.contexts, &core, accept));
    let contexts = Arc::clone(&typed.contexts);
    let requests = Arc::clone(&typed.requests);
    client.handle_ext_request(
        "x/typed_request",
        decode_ext_request_registration(
            "x/typed_request",
            |payload| text_member(payload, "message"),
            move |message, context| {
                requests.lock().unwrap().push(json!({ "message": message }));
                contexts.lock().unwrap().push(context);
                let response = json!({ "ok": true, "echoedMessage": message });
                Box::pin(std::future::ready(Ok(response)))
            },
        ),
    );
    let notifications = Arc::clone(&typed.notifications);
    client.handle_ext_notification(
        "x/typed_notification",
        decode_ext_notification_registration(
            "x/typed_notification",
            |payload| payload["count"].as_u64().ok_or_else(|| "count".to_owned()),
            move |count| {
                let count = json!({ "count": count });
                notifications.lock().unwrap().push(count);
                Box::pin(std::future::ready(Ok(())))
            },
        ),
    );
    typed
}

/// Handshake, login, a session and one prompt with the mock peer.
async fn prompt_mock(client: &AcpConnectionClient) -> Result<Value, AcpError> {
    let agent = client.agent();
    let request = json!({
        "protocolVersion": 1,
        "clientCapabilities": {
            "fs": { "readTextFile": false, "writeTextFile": false },
            "terminal": false,
            "elicitation": { "form": {} },
        },
        "clientInfo": { "name": "effect-acp-test", "version": "0.0.0" },
    });
    let initialized = within(agent.initialize(request)).await?;
    assert_eq!(initialized["protocolVersion"], 2);
    within(agent.authenticate(json!({ "methodId": "cursor_login" }))).await?;
    let create = agent.create_session(json!({ "cwd": "/workspace", "mcpServers": [] }));
    let session = within(create).await?;
    assert_eq!(session["sessionId"], "mock-session-1");
    let mode = json!({ "sessionId": "mock-session-1", "modeId": "code" });
    let mode_error = within(agent.set_session_mode(mode)).await.unwrap_err();
    assert_eq!(mode_error.code, -32601);
    let prompt = json!({
        "sessionId": "mock-session-1",
        "prompt": [{ "type": "text", "text": "hello" }],
    });
    within(agent.prompt(prompt)).await
}

fn assert_typed_messages(typed: &Typed) {
    assert_eq!(
        seen(&typed.requests),
        [json!({ "message": "hello from typed request" })]
    );
    assert_eq!(seen(&typed.notifications), [json!({ "count": 2 })]);
}

// client.test.ts:196
#[tokio::test]
async fn retains_only_transformed_updates_in_raw_notifications_and_handlers() {
    let calls = Arc::new(AtomicUsize::new(0));
    let normalized = json!({
        "sessionId": "session-1",
        "update": {
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "Image data omitted." },
        },
    });
    let image = "A".repeat(1_048_576);
    let (counted, replacement, data) = (Arc::clone(&calls), normalized.clone(), image.clone());
    let (client, peer) = connect(AcpConnectionOptions {
        transform_session_update: Some(Arc::new(move |notification| {
            if notification["update"]["content"]["type"] != "image" {
                return notification;
            }
            assert!(notification["update"]["content"]["data"] == data.as_str());
            counted.fetch_add(1, Ordering::Relaxed);
            replacement.clone()
        })),
        ..AcpConnectionOptions::default()
    });
    let (handler, mut updates) = channel();
    client.handle_session_update(handler);
    peer.send(&update(
        "session-1",
        json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "image", "data": image, "mimeType": "image/png" },
        }),
    ));
    assert_eq!(within(updates.recv()).await.unwrap(), normalized);
    let retained = within(client.raw_notifications().next()).await.unwrap();
    assert_eq!(
        *retained,
        AcpIncomingNotification::SessionUpdate { params: normalized }
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

// client.test.ts:252
#[tokio::test]
async fn keeps_the_json_rpc_error_of_a_failed_v2_idle() {
    let (client, peer) = connect(AcpConnectionOptions::default());
    let (handler, mut updates) = channel();
    client.handle_session_update(handler);
    let idle = json!({
        "sessionUpdate": "state_update",
        "state": "idle",
        "stopReason": "error",
        "error": {
            "code": -32000,
            "message": "Please sign in to Claude",
            "data": { "retry": false },
        },
    });
    peer.send(&update("session-1", idle.clone()));
    assert_eq!(within(updates.recv()).await.unwrap()["update"], idle);
}

// client.test.ts:293, with the process exit as a scripted termination error
#[tokio::test]
async fn reports_an_idle_exit_and_rejects_later_requests_and_notifications() {
    let (terminated, mut terminations) = mpsc::unbounded_channel();
    let exited = AcpError::process_exited(Some(143), None, Some(42), None);
    let reason = exited.clone();
    let (client, mut peer) = connect(AcpConnectionOptions {
        termination_error: Some(Arc::new(move || {
            Box::pin(std::future::ready(reason.clone()))
        })),
        on_termination: Some(Arc::new(move |error| {
            let _ = terminated.send(error);
            Box::pin(std::future::ready(()))
        })),
        ..AcpConnectionOptions::default()
    });
    let agent = client.agent();
    initialize(agent, &mut peer, v2_agent()).await;
    peer.end_input();
    assert_eq!(within(terminations.recv()).await, Some(exited.clone()));
    let create = json!({ "cwd": "/workspace", "mcpServers": [] });
    for result in [
        within(client.raw_request("x/echo", json!({}))).await,
        within(client.raw_notify("x/notify", json!({})))
            .await
            .map(|()| Value::Null),
        within(agent.cancel(json!({ "sessionId": "mock-session-1" })))
            .await
            .map(|()| Value::Null),
        within(agent.create_session(create)).await,
    ] {
        assert_eq!(result, Err(exited.clone()));
    }
}

// client.test.ts:349
#[tokio::test]
async fn initializes_prompts_receives_updates_and_handles_permission_requests() {
    let (client, peer) = connect(AcpConnectionOptions::default());
    tokio::spawn(Mock::default().run(peer));
    let typed = handle_mock_requests(&client);
    let (updates, completions) = (Seen::default(), Seen::default());
    client.handle_session_update(recording(&updates));
    client.handle_elicitation_complete(recording(&completions));

    let response = prompt_mock(&client).await.unwrap();
    assert_eq!(response["stopReason"], "end_turn");
    assert_eq!(seen(&updates).len(), 2);
    assert_eq!(seen(&completions).len(), 1);
    assert_typed_messages(&typed);
    let raw = client.raw_notifications();
    let first = within(raw.next()).await.unwrap();
    let second = within(raw.next()).await.unwrap();
    assert_eq!(first.method(), "session/update");
    assert_eq!(second.method(), "elicitation/complete");

    let contexts = seen(&typed.contexts);
    let methods: Vec<&str> = contexts.iter().map(|context| &*context.method).collect();
    assert_eq!(
        methods,
        [
            "session/request_permission",
            "elicitation/create",
            "x/typed_request"
        ]
    );
    let mut ids: Vec<&str> = contexts
        .iter()
        .map(|context| &*context.request_id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 3);

    let echoed = within(client.raw_request("x/echo", json!({ "hello": "world" }))).await;
    assert_eq!(
        echoed.unwrap(),
        json!({ "echoedMethod": "x/echo", "echoedParams": { "hello": "world" } })
    );
}

// client.test.ts:466
#[tokio::test]
async fn hides_the_values_of_an_invalid_typed_extension_payload() {
    let (client, peer) = connect(AcpConnectionOptions::default());
    let mock = Mock {
        bad_typed_request: true,
        ..Mock::default()
    };
    tokio::spawn(mock.run(peer));
    handle_mock_requests(&client);
    let error = prompt_mock(&client).await.unwrap_err();
    assert_eq!(error.code, -32602);
    assert_eq!(
        error.to_string(),
        "Invalid payload for ACP extension method 'x/typed_request'."
    );
    assert!(!format!("{error:?}").contains("123"));
}

// client.test.ts:537
#[tokio::test]
async fn preserves_v2_structured_diff_semantics() {
    let (client, peer) = connect(AcpConnectionOptions::default());
    let mock = Mock {
        v2_diff: true,
        ..Mock::default()
    };
    tokio::spawn(mock.run(peer));
    handle_mock_requests(&client);
    let updates = Seen::default();
    client.handle_session_update(recording(&updates));
    prompt_mock(&client).await.unwrap();
    let updates = seen(&updates);
    let diff = updates
        .iter()
        .find(|notification| notification["update"]["sessionUpdate"] == "tool_call_update");
    assert_eq!(diff.unwrap()["update"], diff_update());
}

// client.test.ts:620
#[tokio::test]
async fn replays_buffered_notifications_to_handlers_registered_after_they_arrive() {
    let (client, peer) = connect(AcpConnectionOptions::default());
    tokio::spawn(Mock::default().run(peer));
    let typed = handle_mock_requests(&client);
    prompt_mock(&client).await.unwrap();
    let (updates, completions) = (Seen::default(), Seen::default());
    client.handle_session_update(recording(&updates));
    client.handle_elicitation_complete(recording(&completions));
    within(client.deliver_buffered()).await;
    let kinds: Vec<Value> = seen(&updates)
        .iter()
        .map(|notification| notification["update"]["sessionUpdate"].clone())
        .collect();
    assert_eq!(kinds, ["plan_update", "state_update"]);
    assert_eq!(seen(&completions).len(), 1);
    assert_typed_messages(&typed);
}

fn permission_params() -> Value {
    json!({
        "sessionId": "session-1",
        "title": "Shared tool",
        "subject": {
            "type": "tool_call",
            "toolCall": { "toolCallId": "shared-tool", "title": "Shared tool" },
        },
        "options": [{ "optionId": "allow", "name": "Allow", "kind": "allow_once" }],
    })
}

// client.test.ts:1161
#[tokio::test]
async fn preserves_exact_ids_for_parallel_requests_with_identical_payloads() {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    let (contexts, payloads) = (Seen::default(), Seen::default());
    client.handle_request_permission(observing(&contexts, &payloads, allow()));
    let frames = ["permission-a", "permission-b"]
        .map(|id| request(id, "session/request_permission", permission_params()));
    peer.send_bytes(frames.map(|frame| format!("{frame}\n")).concat());

    let mut answers = [peer.recv().await, peer.recv().await];
    answers.sort_by_key(|answer| answer["id"].to_string());
    for (answer, id) in answers.iter().zip(["permission-a", "permission-b"]) {
        assert_eq!(answer["id"], id);
        assert_eq!(answer["result"], allow());
    }
    let mut contexts = seen(&contexts);
    contexts.sort_by(|left, right| left.request_id.cmp(&right.request_id));
    assert_eq!(
        contexts,
        ["permission-a", "permission-b"].map(|id| AcpRequestContext {
            request_id: id.to_owned(),
            method: "session/request_permission".to_owned(),
        })
    );
    assert_eq!(seen(&payloads)[0]["toolCall"]["toolCallId"], "shared-tool");
}

// client.test.ts:1217
#[tokio::test]
async fn answers_each_request_whose_handler_panics_and_keeps_reading() {
    let logs: Seen<String> = Seen::default();
    let sink = Arc::clone(&logs);
    let (client, mut peer) = connect(AcpConnectionOptions {
        log_warning: Some(Arc::new(move |message, _| {
            sink.lock().unwrap().push(message.to_owned());
        })),
        ..AcpConnectionOptions::default()
    });
    client.handle_request_permission(Arc::new(|_, _| panic!("handler bug")));
    client.handle_ext_request("x/dies", Arc::new(|_, _| panic!("handler bug")));
    client.handle_ext_notification("x/notification-dies", Arc::new(|_| panic!("handler bug")));
    client.handle_session_update(Arc::new(|_| panic!("handler bug")));
    let (handler, mut updates) = channel();
    client.handle_session_update(handler);
    client.handle_ext_request("x/test", answering(json!({ "ok": true })));

    let permission = request(
        "permission-a",
        "session/request_permission",
        permission_params(),
    );
    peer.send(&permission);
    let died = peer.recv().await;
    assert_eq!(died["id"], "permission-a");
    assert_eq!(
        died["error"],
        json!({ "code": -32603, "message": "Internal error" })
    );
    peer.send(&request("ext-a", "x/dies", json!({})));
    let died = peer.recv().await;
    assert_eq!(died["id"], "ext-a");
    assert_eq!(died["error"]["code"], -32603);

    peer.send(&json!({ "jsonrpc": "2.0", "method": "x/notification-dies", "params": {} }));
    let chunk = json!({
        "sessionUpdate": "agent_message_chunk",
        "content": { "type": "text", "text": "hi" },
    });
    peer.send(&update("session-1", chunk));
    let delivered = within(updates.recv()).await.unwrap();
    assert_eq!(delivered["sessionId"], "session-1");
    peer.send(&request("ext-b", "x/test", json!({ "hello": "world" })));
    let answered = peer.recv().await;
    assert_eq!(answered["id"], "ext-b");
    assert_eq!(answered["result"], json!({ "ok": true }));

    let mut logs = seen(&logs);
    logs.sort_unstable();
    assert_eq!(
        logs,
        [
            "ACP extension request handler failed for 'x/dies'",
            "ACP notification handler failed",
            "ACP notification handler failed",
            "ACP request handler failed for 'session/request_permission'",
        ]
    );
}

// client.test.ts:1319
#[tokio::test]
async fn hands_titled_multi_select_elicitation_fields_to_the_handler() {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    let (contexts, payloads) = (Seen::default(), Seen::default());
    let accept = json!({ "action": "accept", "content": { "areas": ["ui"] } });
    client.handle_elicitation(observing(&contexts, &payloads, accept.clone()));
    let schema = json!({
        "type": "object",
        "properties": {
            "areas": {
                "type": "array",
                "title": "Areas",
                "items": {
                    "anyOf": [
                        { "const": "api", "title": "API", "description": "Server routes" },
                        { "const": "ui", "title": "Interface" },
                    ],
                },
            },
        },
        "required": ["areas"],
    });
    let params = json!({
        "sessionId": "session-1",
        "mode": "form",
        "message": "Pick areas",
        "requestedSchema": schema,
    });
    peer.send(&request("elicitation", "elicitation/create", params));
    assert_eq!(peer.recv().await["result"], accept);
    assert_eq!(seen(&payloads)[0]["requestedSchema"], schema);
}

// client.test.ts:1503
#[tokio::test]
async fn routes_mcp_over_acp_callbacks() {
    let (client, peer) = connect(AcpConnectionOptions::default());
    let mock = Mock {
        mcp_over_acp: true,
        ..Mock::default()
    };
    tokio::spawn(mock.run(peer));
    handle_mock_requests(&client);
    let calls: Seen<&str> = Seen::default();
    let step = |name: &'static str, response: Value| -> RequestHandler {
        let calls = Arc::clone(&calls);
        Arc::new(move |_, _| {
            calls.lock().unwrap().push(name);
            Box::pin(std::future::ready(Ok(response.clone())))
        })
    };
    client.handle_mcp_connect(step("connect", json!({ "connectionId": "connection-1" })));
    client.handle_mcp_message(step("message", json!({ "tools": [] })));
    client.handle_mcp_disconnect(step("disconnect", json!({})));
    let (notified, notifications) = (Arc::clone(&calls), Seen::default());
    let record = recording(&notifications);
    client.handle_mcp_notification(Arc::new(move |notification| {
        notified.lock().unwrap().push("notification");
        record(notification)
    }));
    prompt_mock(&client).await.unwrap();

    // Another task answers the requests, so the notification has no fixed place among them.
    let mut calls = seen(&calls);
    let at = calls.iter().position(|call| *call == "notification");
    calls.remove(at.unwrap());
    assert_eq!(calls, ["connect", "message", "disconnect"]);
    assert_eq!(
        seen(&notifications),
        [json!({ "connectionId": "connection-1", "method": "notifications/initialized" })]
    );
}

// client.test.ts:1561
#[tokio::test]
async fn preserves_future_content_and_session_update_variants() {
    let (client, peer) = connect(AcpConnectionOptions::default());
    let mock = Mock {
        unknown_variants: true,
        ..Mock::default()
    };
    tokio::spawn(mock.run(peer));
    handle_mock_requests(&client);
    let updates = Seen::default();
    client.handle_session_update(recording(&updates));
    prompt_mock(&client).await.unwrap();
    let updates = seen(&updates);
    assert_eq!(
        updates[0]["update"],
        json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": "future-content",
            "content": {
                "type": "_t3_unknown",
                "originalType": "chart",
                "raw": { "type": "chart", "points": [] },
            },
        })
    );
    assert_eq!(
        updates[1]["update"],
        json!({
            "sessionUpdate": "_t3_unknown",
            "originalSessionUpdate": "timeline_update",
            "raw": { "sessionUpdate": "timeline_update", "entries": [] },
        })
    );
}

// client.test.ts:1617
#[tokio::test]
async fn normalizes_v1_session_notices_and_null_tool_names() {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    initialize(client.agent(), &mut peer, json!({ "protocolVersion": 1 })).await;
    let notice = json!({
        "sessionUpdate": "notice",
        "severity": "warning",
        "title": "MCP server unavailable",
        "description": "Continuing without it.",
    });
    let untitled = json!({ "sessionUpdate": "notice", "severity": "info" });
    let tool = json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "c",
        "status": "completed",
    });
    let mut unnamed = tool.clone();
    unnamed["name"] = Value::Null;
    for sent in [&notice, &untitled, &unnamed] {
        peer.send(&update("session-1", sent.clone()));
    }
    let raw = client.raw_notifications();
    let unknown = json!({
        "sessionUpdate": "_t3_unknown",
        "originalSessionUpdate": "notice",
        "raw": untitled,
    });
    for expected in [notice, unknown, tool] {
        let received = within(raw.next()).await.unwrap();
        assert_eq!(received.params()["update"], expected);
    }
}

fn elicitation_form() -> Value {
    json!({
        "sessionId": "session-1",
        "mode": "form",
        "message": "Continue?",
        "requestedSchema": {
            "type": "object",
            "properties": { "choice": { "type": "string" } },
            "required": ["choice"],
        },
    })
}

// client.test.ts:1691, all three actions
#[tokio::test]
async fn returns_a_flat_action_and_preserves_the_legacy_response() {
    for answer in [
        json!({ "action": "accept", "content": { "choice": "yes" } }),
        json!({ "action": "decline" }),
        json!({ "action": "cancel" }),
    ] {
        for method in ["elicitation/create", "session/elicitation"] {
            let (client, mut peer) = connect(AcpConnectionOptions::default());
            let mut response = answer.clone();
            response["_meta"] = json!({ "trace": "fixture" });
            let (contexts, payloads) = (Seen::default(), Seen::default());
            client.handle_elicitation(observing(&contexts, &payloads, response.clone()));
            peer.send(&request(71, method, elicitation_form()));
            let expected = if method == "elicitation/create" {
                response
            } else {
                json!({ "action": answer, "_meta": { "trace": "fixture" } })
            };
            assert_eq!(
                peer.recv().await,
                json!({ "jsonrpc": "2.0", "id": 71, "result": expected })
            );
            assert_eq!(seen(&payloads), [elicitation_form()]);
        }
    }
}

// client.test.ts:1726, both wire versions
#[tokio::test]
async fn rejects_a_url_elicitation_the_client_did_not_advertise() {
    for answer in [
        json!({ "protocolVersion": 1, "agentCapabilities": {} }),
        v2_agent(),
    ] {
        let (client, mut peer) = connect(AcpConnectionOptions::default());
        initialize(client.agent(), &mut peer, answer).await;
        let (contexts, payloads) = (Seen::default(), Seen::default());
        let accept = json!({ "action": "accept" });
        client.handle_elicitation(observing(&contexts, &payloads, accept));
        let params = json!({
            "sessionId": "session-1",
            "mode": "url",
            "message": "Sign in",
            "url": "https://example.test/auth",
            "elicitationId": "auth-1",
        });
        peer.send(&request(81, "elicitation/create", params));
        assert_eq!(
            peer.recv().await["error"],
            json!({
                "code": -32602,
                "message": "Elicitation mode 'url' was not advertised by the client.",
            })
        );
        assert_eq!(seen(&payloads).len(), 0);
    }
}

// client.test.ts:1773, both methods
#[tokio::test]
async fn delivers_elicitation_completions_to_the_handler() {
    for method in ["elicitation/complete", "session/elicitation/complete"] {
        let (client, peer) = connect(AcpConnectionOptions::default());
        let (handler, mut completions) = channel();
        client.handle_elicitation_complete(handler);
        let params = json!({ "elicitationId": "elicitation-1" });
        peer.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
        assert_eq!(within(completions.recv()).await, Some(params));
    }
}

// client.test.ts:1795
#[tokio::test]
async fn rejects_a_malformed_elicitation_without_calling_the_handler() {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    let (contexts, payloads) = (Seen::default(), Seen::default());
    client.handle_elicitation(observing(
        &contexts,
        &payloads,
        json!({ "action": "cancel" }),
    ));
    let mut params = elicitation_form();
    params["message"] = json!(123);
    peer.send(&request(73, "elicitation/create", params));
    assert_eq!(peer.recv().await["error"]["code"], -32602);
    assert_eq!(seen(&payloads).len(), 0);
}

// client.test.ts:1820
#[tokio::test]
async fn returns_method_not_found_without_a_handler() {
    let (_client, mut peer) = connect(AcpConnectionOptions::default());
    peer.send(&request(74, "elicitation/create", elicitation_form()));
    assert_eq!(peer.recv().await["error"]["code"], -32601);
}

async fn answer_of(client: &AcpConnectionClient, peer: &mut Peer, error: AcpError) -> Value {
    client.handle_request_permission(Arc::new(move |_, _| {
        Box::pin(std::future::ready(Err(error.clone())))
    }));
    peer.send(&request(
        0,
        "session/request_permission",
        permission_params(),
    ));
    peer.recv().await
}

// protocol.test.ts:823, the typed failures; the defect is in the panic test above
#[tokio::test]
async fn answers_a_core_handler_failure_with_a_standard_acp_error() {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    for data in [Value::Null, json!({ "field": "name" })] {
        let mut error = AcpError::invalid_params("bad input");
        error.data = Some(data.clone());
        assert_eq!(
            answer_of(&client, &mut peer, error).await,
            json!({
                "jsonrpc": "2.0",
                "id": 0,
                "error": { "code": -32602, "message": "bad input", "data": data },
            })
        );
    }
    let answer = answer_of(&client, &mut peer, AcpError::input_stream_ended()).await;
    assert_eq!(
        answer["error"],
        json!({
            "code": -32603,
            "message": "ACP request handler failed for method 'session/request_permission'",
        })
    );
}

#[tokio::test]
async fn a_waiting_request_holds_up_neither_requests_nor_a_prompt() {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    client.handle_request_permission(Arc::new(|_, _| Box::pin(std::future::pending())));
    client.handle_read_text_file(answering(json!({ "content": "text" })));
    let prompt = client
        .agent()
        .start_prompt(json!({ "sessionId": "session-1", "prompt": [] }))
        .await
        .unwrap();
    let prompted = peer.recv().await;
    peer.send(&request(
        1,
        "session/request_permission",
        permission_params(),
    ));
    let read = json!({ "sessionId": "session-1", "path": "/workspace/a.txt" });
    peer.send(&request(2, "fs/read_text_file", read));
    assert_eq!(
        peer.recv().await,
        json!({ "jsonrpc": "2.0", "id": 2, "result": { "content": "text" } })
    );
    peer.send(&success(&prompted, json!({})));
    let idle = json!({ "sessionUpdate": "state_update", "state": "idle" });
    peer.send(&update("session-1", idle));
    assert_eq!(
        within(prompt.wait()).await.unwrap(),
        json!({ "stopReason": "end_turn" })
    );
}

#[tokio::test]
async fn a_handler_that_waits_for_the_prompt_does_not_hold_it_back() {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    let ended = Arc::new(tokio::sync::Notify::new());
    let (started, mut handled) = mpsc::unbounded_channel();
    let waits_for = Arc::clone(&ended);
    client.handle_session_update(Arc::new(move |_| {
        let (started, ended) = (started.clone(), Arc::clone(&waits_for));
        Box::pin(async move {
            let _ = started.send("started");
            ended.notified().await;
            let _ = started.send("ended");
            Ok(())
        })
    }));
    let prompt = client
        .agent()
        .start_prompt(json!({ "sessionId": "session-1", "prompt": [] }))
        .await
        .unwrap();
    let prompted = peer.recv().await;
    peer.send(&success(&prompted, json!({})));
    let idle = json!({ "sessionUpdate": "state_update", "state": "idle" });
    peer.send(&update("session-1", idle));
    within(prompt.wait()).await.unwrap();
    assert_eq!(handled.try_recv(), Ok("started"));
    ended.notify_one();
    assert_eq!(within(handled.recv()).await, Some("ended"));
}

#[tokio::test]
async fn answers_empty_file_and_terminal_results_with_an_object() {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    client.handle_write_text_file(answering(Value::Null));
    client.handle_terminal_kill(answering(Value::Null));
    client.handle_terminal_release(answering(Value::Null));
    let terminal = json!({ "sessionId": "s", "terminalId": "t" });
    for (id, method, params) in [
        (
            1,
            "fs/write_text_file",
            json!({ "sessionId": "s", "path": "/workspace/a.txt", "content": "" }),
        ),
        (2, "terminal/kill", terminal.clone()),
        (3, "terminal/release", terminal),
    ] {
        peer.send(&request(id, method, params));
        assert_eq!(
            peer.recv().await,
            json!({ "jsonrpc": "2.0", "id": id, "result": {} })
        );
    }
    peer.send(&request(4, "terminal/kill", json!({ "sessionId": 1 })));
    assert_eq!(
        peer.recv().await["error"],
        json!({ "code": -32603, "message": "Internal error" })
    );
}

#[tokio::test]
async fn unknown_extension_handlers_get_what_no_other_handler_takes() {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    peer.send(&request(1, "x/other", json!({})));
    assert_eq!(peer.recv().await["error"]["code"], -32601);

    let methods: Seen<String> = Seen::default();
    let requested = Arc::clone(&methods);
    client.handle_unknown_ext_request(Arc::new(move |method, params, _| {
        requested.lock().unwrap().push(method);
        Box::pin(std::future::ready(Ok(params)))
    }));
    let notified = Arc::clone(&methods);
    client.handle_unknown_ext_notification(Arc::new(move |method, _| {
        notified.lock().unwrap().push(method);
        Box::pin(std::future::ready(Ok(())))
    }));
    client.handle_ext_request("x/known", answering(json!("known")));
    peer.send(&json!({ "jsonrpc": "2.0", "method": "x/note", "params": {} }));
    peer.send(&request(2, "x/other", json!({ "a": 1 })));
    assert_eq!(peer.recv().await["result"], json!({ "a": 1 }));
    peer.send(&request(3, "x/known", json!({})));
    assert_eq!(peer.recv().await["result"], "known");
    assert_eq!(seen(&methods), ["x/note", "x/other"]);
}

#[tokio::test]
async fn dropping_the_client_closes_the_connection_and_stops_its_handlers() {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    let agent = client.agent().clone();
    let (started, mut handling) = mpsc::unbounded_channel();
    client.handle_request_permission(Arc::new(move |_, _| {
        let started = started.clone();
        Box::pin(async move {
            let _ = started.send(());
            std::future::pending().await
        })
    }));
    peer.send(&request(
        1,
        "session/request_permission",
        permission_params(),
    ));
    within(handling.recv()).await.unwrap();
    drop(client);
    assert_eq!(peer.line().await, None);
    assert!(within(agent.list_sessions(json!({}))).await.is_err());
    drop(agent);
    // The sender lives in the handler and in its running call.
    assert_eq!(within(handling.recv()).await, None);
}

#[tokio::test]
async fn updates_that_arrive_during_a_replay_stay_behind_the_buffered_ones() {
    let (client, mut peer) = connect(AcpConnectionOptions::default());
    let chunk = |text: &str| {
        let content = json!({ "type": "text", "text": text });
        let chunk = json!({ "sessionUpdate": "agent_message_chunk", "content": content });
        update("session-1", chunk)
    };
    peer.send(&chunk("1"));
    peer.send(&chunk("2"));
    // The answer comes after both updates were read.
    exchange(
        &mut peer,
        client.raw_request("x/ping", json!({})),
        json!({}),
    )
    .await;
    let (handler, mut updates) = channel();
    client.handle_session_update(handler);
    peer.send(&chunk("3"));
    for text in ["1", "2", "3"] {
        let received = within(updates.recv()).await.unwrap();
        assert_eq!(received["update"]["content"]["text"], text);
    }
}
