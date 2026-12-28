#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `packages/effect-codex-app-server/src/client.test.ts`. The line above each test is the one in
//! that file. The TypeScript mock peer is a Node script; its answers are given here over pipes.

use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, DuplexStream, Lines};

use super::super::errors::CodexAppServerTransportOperation;
use super::*;
use crate::node_child_process::{ChildCommand, spawn_child};

fn options() -> CodexAppServerClientOptions {
    CodexAppServerClientOptions::new(Arc::new(|_, _| {}))
}

struct Peer {
    input: DuplexStream,
    output: Lines<BufReader<DuplexStream>>,
}

impl Peer {
    async fn take(&mut self) -> Value {
        serde_json::from_str(&self.output.next_line().await.unwrap().unwrap()).unwrap()
    }

    async fn send(&mut self, message: &Value) {
        self.input
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
    }
}

fn client() -> (CodexAppServerClient, Peer) {
    let (stdout, input) = tokio::io::duplex(64 * 1024);
    let (stdin, output) = tokio::io::duplex(64 * 1024);
    let client = make(
        make_child_stdio(Some(stdout), Some(stdin), ready(())),
        options(),
        None,
    );
    let peer = Peer {
        input,
        output: BufReader::new(output).lines(),
    };
    (client, peer)
}

fn seen() -> Arc<Mutex<Vec<Value>>> {
    Arc::new(Mutex::new(Vec::new()))
}

fn collect(seen: &Arc<Mutex<Vec<Value>>>) -> ServerNotificationHandler {
    let seen = Arc::clone(seen);
    Arc::new(move |payload| {
        seen.lock().unwrap().push(payload.unwrap());
        ready(Ok(())).boxed()
    })
}

fn initialize_params() -> Value {
    json!({
        "clientInfo": {
            "name": "effect-codex-app-server-test",
            "title": "Effect Codex App Server Test",
            "version": "0.0.0",
        },
        "capabilities": { "experimentalApi": true, "optOutNotificationMethods": null },
    })
}

// :42
#[tokio::test]
async fn initializes_handles_server_requests_and_reads_account_and_skills_data() {
    let (client, mut peer) = client();
    let user_input_requests = seen();
    client.handle_server_request("item/tool/requestUserInput", {
        let requests = Arc::clone(&user_input_requests);
        Arc::new(move |payload| {
            requests.lock().unwrap().push(payload.unwrap());
            ready(Ok(Some(
                json!({ "answers": { "approved": { "answers": ["yes"] } } }),
            )))
            .boxed()
        })
    });
    let message_deltas = seen();
    client.handle_server_notification("item/agentMessage/delta", collect(&message_deltas));

    let question = json!({
        "isBlocking": true,
        "itemId": "item-approval-1",
        "threadId": "thread-1",
        "turnId": "turn-1",
        "questions": [{
            "id": "approved",
            "header": "Approve",
            "question": "Continue with the mock skills request?",
            "options": [{ "label": "yes", "description": "Approve the request" }],
        }],
    });
    let delta = json!({
        "delta": "Mock server is ready.",
        "itemId": "item-1",
        "threadId": "thread-1",
        "turnId": "turn-1",
    });
    let account = json!({
        "account": { "type": "chatgpt", "email": "mock@example.com", "planType": "plus" },
        "requiresOpenaiAuth": false,
    });
    let skills = json!({ "data": [{ "cwd": "/peer", "errors": [], "skills": [] }] });
    tokio::join!(
        async {
            let initialized = client
                .request("initialize", Some(&initialize_params()))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(initialized["userAgent"], "mock-codex-app-server");
            client.notify("initialized", None).await.unwrap();
            assert_eq!(
                client.request("account/read", Some(&json!({}))).await,
                Ok(Some(account.clone()))
            );
            assert_eq!(
                client
                    .request("skills/list", Some(&json!({ "cwds": ["/peer"] })))
                    .await,
                Ok(Some(skills.clone()))
            );
        },
        async {
            assert_eq!(
                peer.take().await,
                json!({ "id": 1, "method": "initialize", "params": initialize_params() })
            );
            peer.send(&json!({ "id": 1, "result": { "userAgent": "mock-codex-app-server" } }))
                .await;
            assert_eq!(peer.take().await, json!({ "method": "initialized" }));
            peer.send(&json!({ "method": "item/agentMessage/delta", "params": delta }))
                .await;
            assert_eq!(peer.take().await["method"], "account/read");
            peer.send(&json!({ "id": 2, "result": account })).await;
            assert_eq!(peer.take().await["method"], "skills/list");
            peer.send(&json!({
                "id": 10_000,
                "method": "item/tool/requestUserInput",
                "params": question,
            }))
            .await;
            assert_eq!(
                peer.take().await,
                json!({
                    "id": 10_000,
                    "result": { "answers": { "approved": { "answers": ["yes"] } } },
                })
            );
            peer.send(&json!({ "id": 3, "result": skills })).await;
        }
    );
    assert_eq!(*user_input_requests.lock().unwrap(), [question]);
    assert_eq!(*message_deltas.lock().unwrap(), [delta]);
}

// :136, with a pipe that holds far less than the diagnostics
#[tokio::test]
async fn drains_stderr_so_large_diagnostics_cannot_block_protocol_responses() {
    let (stderr, mut peer_stderr) = tokio::io::duplex(1024);
    let _tail = make_stderr_tail(Some(stderr));
    let (client, mut peer) = client();
    let params = initialize_params();
    let (response, ()) = tokio::join!(client.request("initialize", Some(&params)), async {
        peer.take().await;
        peer_stderr
            .write_all(&vec![b'x'; 512 * 1024])
            .await
            .unwrap();
        peer.send(&json!({ "id": 1, "result": { "userAgent": "mock-codex-app-server" } }))
            .await;
    });
    assert_eq!(
        response.unwrap().unwrap()["userAgent"],
        "mock-codex-app-server"
    );
}

#[tokio::test]
async fn uses_a_result_before_the_notification_that_follows_it() {
    let (client, mut peer) = client();
    let order = Arc::new(Mutex::new(Vec::new()));
    client.handle_server_notification("thread/goal/updated", {
        let order = Arc::clone(&order);
        Arc::new(move |_| {
            order.lock().unwrap().push("notification");
            ready(Ok(())).boxed()
        })
    });
    let on_result: OnResult = Box::new({
        let order = Arc::clone(&order);
        move |result| {
            assert_eq!(result, &json!({ "goal": null }));
            order.lock().unwrap().push("result");
        }
    });
    let params = json!({});
    let (response, ()) = tokio::join!(
        client.request_then("thread/goal/set", Some(&params), on_result),
        async {
            peer.take().await;
            peer.send(&json!({ "id": 1, "result": { "goal": null } }))
                .await;
            peer.send(&json!({ "method": "thread/goal/updated", "params": {} }))
                .await;
            peer.send(&json!({ "id": 9, "method": "currentTime/read", "params": {} }))
                .await;
            // The reader is past the notification once it answers what came after it.
            peer.take().await;
        }
    );
    assert_eq!(response.unwrap(), Some(json!({ "goal": null })));
    assert_eq!(*order.lock().unwrap(), ["result", "notification"]);
}

// :214
#[tokio::test]
async fn a_dying_notification_handler_leaves_no_request_waiting_on_a_live_app_server() {
    let (client, mut peer) = client();
    client.handle_server_notification(
        "error",
        Arc::new(|_| {
            let failure = CodexAppServerRequestError::internal_error(Some("Injected"));
            ready(Err(CodexHandlerFailure::Die(failure.to_string()))).boxed()
        }),
    );
    let (failure, ()) = tokio::join!(client.raw.request("mock/notifyThenRespond", None), async {
        peer.take().await;
        peer.send(&json!({ "method": "error", "params": { "threadId": "thread-1" } }))
            .await;
    });
    let failure = failure.unwrap_err();
    assert_eq!(
        failure,
        CodexAppServerError::transport(
            CodexAppServerTransportOperation::ReadInputStream,
            "Injected"
        )
    );
    assert_eq!(client.await_termination().await, failure);
    assert_eq!(
        client.raw.request("thread/read", Some(&json!({}))).await,
        Err(failure)
    );
    // Retiring the transport closes the app-server's stdin, so it does not live on unread.
    assert_eq!(peer.output.next_line().await.unwrap(), None);
}

// :284
#[tokio::test]
async fn reports_the_stderr_error_when_the_process_exits_before_initialize() {
    let message = "Error: Missing optional dependency @openai/codex-darwin-arm64. Reinstall Codex: npm install -g @openai/codex@latest";
    let separator = if cfg!(windows) { "&" } else { ";" };
    let mut handle = spawn_child(&ChildCommand {
        command: format!("echo {message} 1>&2{separator} exit 1"),
        shell: true,
        ..ChildCommand::default()
    })
    .unwrap();
    let client = layer_child_process(&mut handle, options());
    let error = client
        .request("initialize", Some(&initialize_params()))
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "CodexAppServerProcessExitedError");
    assert_eq!(
        error.to_string(),
        format!("Codex App Server process exited with code 1: {message}")
    );
}

#[tokio::test]
async fn a_failing_notification_handler_skips_only_the_handlers_after_it() {
    let (client, mut peer) = client();
    let first = seen();
    let skipped = seen();
    let unknown = seen();
    client.handle_server_notification("warning", collect(&first));
    client.handle_server_notification(
        "warning",
        Arc::new(|_| ready(Err(CodexAppServerError::InputStreamEnded.into())).boxed()),
    );
    client.handle_server_notification("warning", collect(&skipped));
    client.handle_unknown_server_notification({
        let unknown = Arc::clone(&unknown);
        Arc::new(move |method, params| {
            unknown.lock().unwrap().push(json!([method, params]));
            ready(Err(CodexAppServerError::InputStreamEnded.into())).boxed()
        })
    });
    let no_filter = json!({});
    let (response, ()) = tokio::join!(client.request("model/list", Some(&no_filter)), async {
        peer.take().await;
        peer.send(&json!({ "method": "warning", "params": 1 }))
            .await;
        peer.send(&json!({ "method": "x/new", "params": 2 })).await;
        peer.send(&json!({ "method": "warning", "params": 3 }))
            .await;
        peer.send(&json!({ "id": 1, "result": null })).await;
    });
    assert_eq!(response.unwrap().unwrap_or(Value::Null), Value::Null);
    assert_eq!(*first.lock().unwrap(), [json!(1), json!(3)]);
    assert!(skipped.lock().unwrap().is_empty());
    assert_eq!(*unknown.lock().unwrap(), [json!(["x/new", 2])]);
}

#[tokio::test]
async fn answers_requests_nobody_handles_with_method_not_found() {
    let (client, mut peer) = client();
    for method in ["item/tool/call", "x/new"] {
        peer.send(&json!({ "id": 1, "method": method, "params": {} }))
            .await;
        assert_eq!(
            peer.take().await["error"],
            json!({ "code": -32601, "message": format!("Method not found: {method}") })
        );
    }
    client.handle_unknown_server_request(Arc::new(|method, params| {
        ready(Ok(Some(json!([method, params])))).boxed()
    }));
    peer.send(&json!({ "id": 2, "method": "x/new", "params": 5 }))
        .await;
    assert_eq!(
        peer.take().await,
        json!({ "id": 2, "result": ["x/new", 5] })
    );
}

// packages/effect-codex-app-server/src/_internal/shared.test.ts:39 for outgoing messages
#[tokio::test]
async fn refuses_a_payload_for_a_method_that_takes_none() {
    let (client, mut peer) = client();
    let payload = json!({ "token": "unexpected-payload-secret" });
    let message = |method: &str| {
        format!("Method '{method}' does not accept a payload during 'encode-payload'")
    };
    let request = client.request("account/logout", Some(&payload)).await;
    assert_eq!(request.unwrap_err().to_string(), message("account/logout"));
    let notify = client.notify("initialized", Some(&payload)).await;
    assert_eq!(notify.unwrap_err().to_string(), message("initialized"));
    client.notify("initialized", None).await.unwrap();
    assert_eq!(peer.take().await, json!({ "method": "initialized" }));
}
