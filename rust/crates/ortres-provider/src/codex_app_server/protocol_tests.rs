#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `packages/effect-codex-app-server/src/protocol.test.ts`. The line above each test is the one in
//! that file.

use std::future::{pending, ready};
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;

use futures::FutureExt as _;
use futures::stream;
use pretty_assertions::assert_eq;
use tokio::io::{AsyncBufReadExt as _, BufReader, DuplexStream, Lines};

use super::super::errors::{CodexAppServerProtocolParseOperation, CodexAppServerRequestOperation};
use super::*;

struct Peer {
    /// Dropping it ends the input.
    input: mpsc::UnboundedSender<Vec<u8>>,
    output: Lines<BufReader<DuplexStream>>,
}

impl Peer {
    fn send(&self, message: &Value) {
        self.send_text(&format!("{message}\n"));
    }

    fn send_text(&self, text: &str) {
        self.input.send(text.as_bytes().to_vec()).unwrap();
    }

    async fn take_line(&mut self) -> String {
        self.output.next_line().await.unwrap().unwrap()
    }

    async fn take(&mut self) -> Value {
        serde_json::from_str(&self.take_line().await).unwrap()
    }

    fn end_input(self) -> Lines<BufReader<DuplexStream>> {
        self.output
    }
}

fn input_stream(
    receiver: mpsc::UnboundedReceiver<Vec<u8>>,
) -> BoxStream<'static, Result<Vec<u8>, String>> {
    stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|chunk| (Ok(chunk), receiver))
    })
    .boxed()
}

/// `makeInMemoryStdio`.
fn in_memory_stdio() -> (CodexAppServerStdio, Peer) {
    let (input, receiver) = mpsc::unbounded_channel();
    let (stdout, output) = tokio::io::duplex(1024 * 1024);
    (
        CodexAppServerStdio {
            stdin: input_stream(receiver),
            stdout: Box::new(stdout),
        },
        Peer {
            input,
            output: BufReader::new(output).lines(),
        },
    )
}

fn no_log() -> LogError {
    Arc::new(|_, _| {})
}

fn options() -> (CodexAppServerPatchedProtocolOptions, Peer) {
    let (stdio, peer) = in_memory_stdio();
    (
        CodexAppServerPatchedProtocolOptions::new(stdio, no_log()),
        peer,
    )
}

fn on_termination(
    options: &mut CodexAppServerPatchedProtocolOptions,
) -> oneshot::Receiver<CodexAppServerError> {
    let (sender, receiver) = oneshot::channel();
    options.on_termination = Some(Box::new(move |error| sender.send(error).unwrap()));
    receiver
}

fn collect_notifications(
    options: &mut CodexAppServerPatchedProtocolOptions,
) -> Arc<Mutex<Vec<CodexAppServerIncomingNotification>>> {
    let notifications = Arc::new(Mutex::new(Vec::new()));
    options.on_notification = Some({
        let notifications = Arc::clone(&notifications);
        Arc::new(move |notification| {
            lock(&notifications).push(notification);
            ready(Ok(())).boxed()
        })
    });
    notifications
}

fn log_events(
    options: &mut CodexAppServerPatchedProtocolOptions,
) -> Arc<Mutex<Vec<CodexAppServerProtocolLogEvent>>> {
    let events = Arc::new(Mutex::new(Vec::new()));
    options.log_incoming = true;
    options.logger = Some({
        let events = Arc::clone(&events);
        Arc::new(move |event| {
            lock(&events).push(event);
            ready(()).boxed()
        })
    });
    events
}

fn notification(method: &str, params: Option<Value>) -> CodexAppServerIncomingNotification {
    CodexAppServerIncomingNotification {
        method: method.to_owned(),
        params,
    }
}

fn number_id(id: u64) -> JsonRpcId {
    JsonRpcId::Number(id.into())
}

/// Sends its value when the future that holds it is dropped, as `Effect.onInterrupt` runs.
struct OnInterrupt<T>(Option<T>, mpsc::UnboundedSender<T>);

impl<T> Drop for OnInterrupt<T> {
    fn drop(&mut self) {
        if let Some(value) = self.0.take() {
            let _ = self.1.send(value);
        }
    }
}

/// A process whose stdin is gone.
struct BrokenPipe;

impl AsyncWrite for BrokenPipe {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<io::Result<usize>> {
        Poll::Ready(Err(io::Error::other("EPIPE")))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

fn exit_error() -> CodexAppServerError {
    CodexAppServerError::ProcessExited {
        code: Some(1),
        signal: None,
        pid: Some(123),
        stderr: None,
    }
}

// :30
#[tokio::test]
async fn encodes_requests_without_a_jsonrpc_field_and_routes_inbound_messages() {
    let (options, mut peer) = options();
    let transport = make_codex_app_server_patched_protocol(options);

    transport.notify("initialized", None).await.unwrap();
    assert_eq!(peer.take_line().await, r#"{"method":"initialized"}"#);

    let initialize_params = json!({
        "clientInfo": {
            "name": "effect-codex-app-server-test",
            "title": "Effect Codex App Server Test",
            "version": "0.0.0",
        },
        "capabilities": { "experimentalApi": true, "optOutNotificationMethods": null },
    });
    let delta = json!({
        "delta": "Hello from the mock peer.",
        "itemId": "item-1",
        "threadId": "thread-1",
        "turnId": "turn-1",
    });
    let input_request = json!({
        "itemId": "item-approval-1",
        "threadId": "thread-1",
        "turnId": "turn-1",
        "questions": [{ "id": "approved", "header": "Approve", "question": "Continue?" }],
    });
    let initialized = json!({
        "userAgent": "mock-codex-app-server",
        "codexHome": "/tmp/codex-home",
        "platformFamily": "unix",
        "platformOs": "macos",
    });
    let (result, ()) = tokio::join!(
        transport.request("initialize", Some(&initialize_params)),
        async {
            assert_eq!(
                peer.take().await,
                json!({ "id": 1, "method": "initialize", "params": initialize_params })
            );
            peer.send(&json!({ "method": "item/agentMessage/delta", "params": delta }));
            peer.send(&json!({
                "id": 77,
                "method": "item/tool/requestUserInput",
                "params": input_request,
            }));
            peer.send(&json!({ "id": 1, "result": initialized }));
        }
    );
    assert_eq!(result, Ok(Some(initialized)));
    assert_eq!(
        transport.take_incoming_notification().await,
        notification("item/agentMessage/delta", Some(delta))
    );
    assert_eq!(
        transport.take_incoming_request().await,
        CodexAppServerIncomingRequest {
            id: number_id(77),
            method: "item/tool/requestUserInput".to_owned(),
            params: Some(input_request),
        }
    );

    let answers = json!({ "answers": { "approved": { "answers": ["yes"] } } });
    transport
        .respond(&number_id(77), Some(&answers))
        .await
        .unwrap();
    assert_eq!(peer.take().await, json!({ "id": 77, "result": answers }));
    transport
        .respond_error(
            &number_id(78),
            &CodexAppServerRequestError::method_not_found("x/test"),
        )
        .await
        .unwrap();
    assert_eq!(
        peer.take().await,
        json!({ "id": 78, "error": { "code": -32601, "message": "Method not found: x/test" } })
    );
}

// :192, without the spans
#[tokio::test]
async fn correlates_concurrent_requests_through_responses_failures_and_interruption() {
    let (options, mut peer) = options();
    let transport = Arc::new(make_codex_app_server_patched_protocol(options));
    let mut requests = Vec::new();
    for method in ["model/list", "account/read", "skills/list"] {
        let transport = Arc::clone(&transport);
        requests.push(tokio::spawn(async move {
            transport.request(method, None).await
        }));
        assert_eq!(peer.take().await["method"], method);
    }
    let interrupted = requests.pop().unwrap();
    let failed = requests.pop().unwrap();
    let answered = requests.pop().unwrap();
    peer.send(&json!({ "id": 2, "error": { "code": -32602, "message": "Invalid params" } }));
    assert_eq!(
        failed.await.unwrap().unwrap_err().tag(),
        "CodexAppServerRequestError"
    );
    peer.send(&json!({ "id": 1, "result": { "value": 1 } }));
    assert_eq!(answered.await.unwrap(), Ok(Some(json!({ "value": 1 }))));
    interrupted.abort();
    assert!(interrupted.await.unwrap_err().is_cancelled());
    assert!(lock(&transport.shared.state).pending.is_empty());

    // A late response for an interrupted request must not affect the next request.
    peer.send(&json!({ "id": 3, "result": {} }));
    let (next, ()) = tokio::join!(transport.request("config/read", None), async {
        assert_eq!(peer.take().await["id"], 4);
        peer.send(&json!({ "id": 4, "result": { "value": 4 } }));
    });
    assert_eq!(next, Ok(Some(json!({ "value": 4 }))));
}

// :281, for chunks of 1, 7 and 1024 bytes
#[tokio::test]
async fn preserves_jsonl_framing_and_utf8_across_input_chunks() {
    for chunk_size in [1, 7, 1024] {
        let (mut options, peer) = options();
        let notifications = collect_notifications(&mut options);
        let events = log_events(&mut options);
        let termination = on_termination(&mut options);
        let _transport = make_codex_app_server_patched_protocol(options);

        let first = "{\"method\":\"x/first\",\r\"params\":{\"text\":\"hé🙂\"}}";
        let second = r#"{"method":"x/second","params":{"value":2}}"#;
        let last = "{\"method\":\"x/final\",\"params\":{\"text\":\"最後\"}}\r";
        let text = format!("\n \t\r\n{first}\r\n\n{second}\n{last}");
        for chunk in text.as_bytes().chunks(chunk_size) {
            peer.input.send(chunk.to_vec()).unwrap();
        }
        let _output = peer.end_input();

        assert_eq!(
            termination.await.unwrap(),
            CodexAppServerError::InputStreamEnded
        );
        assert_eq!(
            *lock(&notifications),
            [
                notification("x/first", Some(json!({ "text": "hé🙂" }))),
                notification("x/second", Some(json!({ "value": 2 }))),
                notification("x/final", Some(json!({ "text": "最後" }))),
            ]
        );
        let raw: Vec<Value> = lock(&events)
            .iter()
            .filter(|event| event.stage == CodexAppServerProtocolLogStage::Raw)
            .map(|event| event.payload.clone())
            .collect();
        assert_eq!(raw, [first, second, last]);
    }
}

// :327, for a newline-terminated and an unfinished message
#[tokio::test]
async fn rejects_an_oversized_message_using_utf8_bytes_before_logging_or_parsing() {
    for unfinished in [false, true] {
        let (mut options, mut peer) = options();
        options.max_incoming_message_bytes = Some(16);
        let notifications = collect_notifications(&mut options);
        let events = log_events(&mut options);
        let termination = on_termination(&mut options);
        let transport = Arc::new(make_codex_app_server_patched_protocol(options));
        let mut pending = Vec::new();
        for method in ["thread/read", "thread/list"] {
            let transport = Arc::clone(&transport);
            pending.push(tokio::spawn(async move {
                transport.request(method, Some(&json!({}))).await
            }));
            peer.take().await;
        }

        // Two 16-byte lines must survive; the 17-byte line is only 15 UTF-16 code units.
        let first = r#"{"method":"xé"}"#;
        let second = r#"{"method":"x/a"}"#;
        let end = if unfinished { "" } else { "\n" };
        let bytes = format!("{first}\n{second}\n{{\"method\":\"éé\"}}{end}").into_bytes();
        // Split a UTF-8 sequence on both sides of the byte limit.
        let first_split = bytes.iter().position(|byte| *byte == 0xc3).unwrap() + 1;
        let last_split = bytes.iter().rposition(|byte| *byte == 0xc3).unwrap() + 1;
        peer.input.send(bytes[..first_split].to_vec()).unwrap();
        peer.input
            .send(bytes[first_split..last_split].to_vec())
            .unwrap();
        peer.input.send(bytes[last_split..].to_vec()).unwrap();

        // The input stays open, so the message is rejected before its end is read.
        let error = termination.await.unwrap();
        assert_eq!(
            error,
            CodexAppServerError::transport(
                CodexAppServerTransportOperation::ReadInputStream,
                "Incoming message exceeded 16 bytes."
            )
        );
        for response in pending {
            assert_eq!(response.await.unwrap(), Err(error.clone()));
        }
        assert_eq!(
            *lock(&notifications),
            [notification("xé", None), notification("x/a", None)]
        );
        let logged: Vec<Value> = lock(&events)
            .iter()
            .map(|event| event.payload.clone())
            .collect();
        assert_eq!(
            logged,
            [
                json!(first),
                json!({ "method": "xé" }),
                json!(second),
                json!({ "method": "x/a" }),
            ]
        );
    }
}

// :401
#[tokio::test]
async fn skips_a_malformed_fragmented_final_line_before_input_stream_termination() {
    let (mut options, mut peer) = options();
    let termination = on_termination(&mut options);
    let transport = make_codex_app_server_patched_protocol(options);
    let (response, _output) = tokio::join!(transport.request("thread/read", None), async move {
        peer.take().await;
        peer.send_text(r#"{"id":1,"#);
        peer.send_text(r#""result":"#);
        peer.end_input()
    });
    let error = termination.await.unwrap();
    assert_eq!(error, CodexAppServerError::InputStreamEnded);
    assert_eq!(response, Err(error));
}

// :429
#[tokio::test]
async fn keeps_processing_protocol_messages_while_an_approval_is_pending() {
    let (mut options, mut peer) = options();
    let decide = Arc::new(Notify::new());
    options.on_request = Some({
        let decide = Arc::clone(&decide);
        Arc::new(move |_| {
            let decide = Arc::clone(&decide);
            async move {
                decide.notified().await;
                Ok(Some(json!({ "decision": "accept" })))
            }
            .boxed()
        })
    });
    let notifications = collect_notifications(&mut options);
    let transport = make_codex_app_server_patched_protocol(options);
    let (response, ()) = tokio::join!(transport.request("thread/read", None), async {
        peer.take().await;
        peer.send_text(concat!(
            r#"{"id":7,"method":"item/tool/requestUserInput","params":{}}"#,
            "\n",
            r#"{"method":"item/agentMessage/delta","params":{"delta":"ok"}}"#,
            "\n",
            r#"{"id":1,"result":{"threadId":"thread-1"}}"#,
            "\n",
        ));
    });
    assert_eq!(response, Ok(Some(json!({ "threadId": "thread-1" }))));
    assert_eq!(lock(&notifications).len(), 1);

    decide.notify_one();
    assert_eq!(
        peer.take().await,
        json!({ "id": 7, "result": { "decision": "accept" } })
    );
}

// :469
#[tokio::test]
async fn rejects_incoming_requests_after_the_active_handler_limit_is_reached() {
    let (mut options, mut peer) = options();
    let release = watch::Sender::new(false);
    let (started, mut starts) = mpsc::unbounded_channel();
    options.on_request = Some({
        let release = release.clone();
        Arc::new(move |_| {
            let mut released = release.subscribe();
            let started = started.clone();
            async move {
                started.send(()).unwrap();
                released.wait_for(|released| *released).await.unwrap();
                Ok(Some(json!({ "decision": "accept" })))
            }
            .boxed()
        })
    });
    let _transport = make_codex_app_server_patched_protocol(options);
    for id in 1..=33 {
        peer.send(&json!({ "id": id, "method": "item/tool/requestUserInput", "params": {} }));
    }
    assert_eq!(
        peer.take().await,
        json!({
            "id": 33,
            "error": { "code": -32001, "message": "Too many Codex requests are already active." },
        })
    );
    for _ in 0..32 {
        starts.recv().await.unwrap();
    }
    assert!(starts.try_recv().is_err());

    release.send_replace(true);
    for _ in 0..32 {
        assert_eq!(peer.take().await["result"]["decision"], "accept");
    }
}

// :515, for a known and an unknown method
#[tokio::test]
async fn answers_a_request_whose_handler_dies_and_keeps_its_text_out_of_logs() {
    let secret = "codex-handler-secret-sentinel";
    for (method, logged_method) in [
        ("item/tool/requestUserInput", "item/tool/requestUserInput"),
        (secret, "unknown"),
    ] {
        let (stdio, mut peer) = in_memory_stdio();
        let logged = Arc::new(Mutex::new(Vec::new()));
        let log_error: LogError = {
            let logged = Arc::clone(&logged);
            Arc::new(move |message, annotations| {
                lock(&logged).push((message.to_owned(), annotations));
            })
        };
        let mut options = CodexAppServerPatchedProtocolOptions::new(stdio, log_error);
        options.on_request = Some(Arc::new(move |_| {
            ready(Err(CodexHandlerFailure::Die(secret.to_owned()))).boxed()
        }));
        let _transport = make_codex_app_server_patched_protocol(options);
        peer.send(&json!({ "id": 1, "method": method, "params": {} }));
        assert_eq!(
            peer.take().await,
            json!({ "id": 1, "error": { "code": -32603, "message": "Internal error" } })
        );
        assert_eq!(
            *lock(&logged),
            [(
                "Codex request handler failed".to_owned(),
                json!({ "method": logged_method })
            )]
        );
    }
}

#[tokio::test]
async fn answers_a_request_whose_handler_fails_with_the_failure() {
    let (mut options, mut peer) = options();
    options.on_request = Some(Arc::new(|request| {
        let error: CodexHandlerFailure = if request.method == "x/ended" {
            CodexAppServerError::InputStreamEnded.into()
        } else {
            CodexAppServerRequestError::method_not_found(&request.method).into()
        };
        ready(Err(error)).boxed()
    }));
    let _transport = make_codex_app_server_patched_protocol(options);
    peer.send(&json!({ "id": "a", "method": "x/unknown" }));
    assert_eq!(
        peer.take().await,
        json!({ "id": "a", "error": { "code": -32601, "message": "Method not found: x/unknown" } })
    );
    peer.send(&json!({ "id": "b", "method": "x/ended" }));
    assert_eq!(
        peer.take().await["error"],
        json!({
            "code": -32603,
            "message": "Codex App Server request handler failed for method 'x/ended'",
        })
    );
}

// :564
#[tokio::test]
async fn releases_a_waiting_request_handler_when_codex_resolves_its_request() {
    let (mut options, mut peer) = options();
    options.on_request = Some(Arc::new(|request| {
        if request.id == number_id(33) {
            ready(Ok(Some(json!({ "decision": "accept" })))).boxed()
        } else {
            pending().boxed()
        }
    }));
    let _transport = make_codex_app_server_patched_protocol(options);
    let method = "item/commandExecution/requestApproval";
    for id in 1..=32 {
        peer.send(&json!({ "id": id, "method": method, "params": {} }));
    }
    for id in 1..=32 {
        peer.send(&json!({
            "method": "serverRequest/resolved",
            "params": { "threadId": "thread-1", "requestId": id },
        }));
    }
    peer.send(&json!({ "id": 33, "method": method, "params": {} }));
    assert_eq!(
        peer.take().await,
        json!({ "id": 33, "result": { "decision": "accept" } })
    );
}

// :604
#[tokio::test]
async fn keeps_numeric_and_string_request_ids_apart_when_codex_resolves_one() {
    let (mut options, peer) = options();
    let (interrupt, mut interrupted) = mpsc::unbounded_channel();
    let (started, mut starts) = mpsc::unbounded_channel();
    options.on_request = Some(Arc::new(move |request| {
        let guard = OnInterrupt(Some(request.id), interrupt.clone());
        started.send(()).unwrap();
        async move {
            let _guard = guard;
            pending().await
        }
        .boxed()
    }));
    let transport = make_codex_app_server_patched_protocol(options);
    let method = "item/commandExecution/requestApproval";
    peer.send(&json!({ "id": 1, "method": method, "params": {} }));
    peer.send(&json!({ "id": "1", "method": method, "params": {} }));
    starts.recv().await.unwrap();
    starts.recv().await.unwrap();
    peer.send(&json!({
        "method": "serverRequest/resolved",
        "params": { "threadId": "thread-1", "requestId": "1" },
    }));
    assert_eq!(
        interrupted.recv().await,
        Some(JsonRpcId::String("1".to_owned()))
    );
    assert!(interrupted.try_recv().is_err());
    let active: Vec<RequestKey> = lock(&transport.shared.state)
        .request_handlers
        .keys()
        .cloned()
        .collect();
    assert_eq!(active, [RequestKey::Number("1".to_owned())]);
}

// :633 and :722, whose finalizer cannot wait here because dropping a future is immediate
#[tokio::test]
async fn interrupts_request_handlers_and_fails_requests_when_the_protocol_terminates() {
    let (mut options, mut peer) = options();
    let (interrupt, mut interrupted) = mpsc::unbounded_channel();
    let (started, mut starts) = mpsc::unbounded_channel();
    options.on_request = Some(Arc::new(move |request| {
        let guard = OnInterrupt(Some(request.id), interrupt.clone());
        started.send(()).unwrap();
        async move {
            let _guard = guard;
            pending().await
        }
        .boxed()
    }));
    let termination = on_termination(&mut options);
    let transport = make_codex_app_server_patched_protocol(options);
    let (response, _output) = tokio::join!(transport.request("thread/read", None), async move {
        peer.take().await;
        peer.send(&json!({ "id": 7, "method": "item/tool/requestUserInput", "params": {} }));
        starts.recv().await.unwrap();
        peer.end_input()
    });
    assert_eq!(interrupted.recv().await, Some(number_id(7)));
    assert_eq!(response, Err(termination.await.unwrap()));
}

// :762
#[tokio::test]
async fn correlates_response_errors_with_the_originating_request() {
    let (options, mut peer) = options();
    let transport = make_codex_app_server_patched_protocol(options);
    let (response, ()) = tokio::join!(transport.request("thread/start", None), async {
        peer.take().await;
        peer.send(&json!({
            "id": 1,
            "error": { "code": -32602, "message": "Invalid params", "data": { "field": "cwd" } },
        }));
    });
    let Err(CodexAppServerError::Request(error)) = response else {
        panic!("Expected Codex App Server request to fail");
    };
    assert_eq!(error.code, (-32602).into());
    assert_eq!(error.error_message, "Invalid params");
    assert_eq!(error.data, Some(json!({ "field": "cwd" })));
    assert_eq!(error.method.as_deref(), Some("thread/start"));
    assert_eq!(error.request_id.as_deref(), Some("1"));
    assert_eq!(
        error.operation,
        Some(CodexAppServerRequestOperation::ReceiveResponse)
    );
}

// :798, without the schema issue counts
#[tokio::test]
async fn logs_decode_failures_without_copying_the_cause_or_wire_payload() {
    let secret = "codex-wire-secret-sentinel";
    let (mut options, peer) = options();
    let events = log_events(&mut options);
    let termination = on_termination(&mut options);
    let _transport = make_codex_app_server_patched_protocol(options);
    let line = format!("{{\"secret\":\"{secret}\"\n");
    peer.send_text(&line.repeat(MAX_CONSECUTIVE_STRAY_LINES + 1));
    let error = termination.await.unwrap();
    assert!(!format!("{error:?}").contains(secret));
    let failed: Vec<CodexAppServerProtocolLogEvent> = lock(&events)
        .iter()
        .filter(|event| event.stage == CodexAppServerProtocolLogStage::DecodeFailed)
        .cloned()
        .collect();
    let expected = CodexAppServerProtocolLogEvent {
        direction: CodexAppServerProtocolLogDirection::Incoming,
        stage: CodexAppServerProtocolLogStage::DecodeFailed,
        payload: json!({ "operation": "decode-wire-message" }),
    };
    assert_eq!(failed, vec![expected; MAX_CONSECUTIVE_STRAY_LINES + 1]);
}

// :831
#[tokio::test]
async fn describes_unroutable_messages_with_safe_structural_diagnostics() {
    let secret = "codex-unroutable-secret-sentinel";
    let (mut options, peer) = options();
    let termination = on_termination(&mut options);
    let _transport = make_codex_app_server_patched_protocol(options);
    let unroutable = json!({ "id": true, "method": "thread/start", "params": { "token": secret } });
    for _ in 0..=MAX_CONSECUTIVE_STRAY_LINES {
        peer.send(&unroutable);
    }
    let CodexAppServerError::ProtocolParse(error) = termination.await.unwrap() else {
        panic!("Expected a protocol parse error");
    };
    assert_eq!(error.method.as_deref(), Some("thread/start"));
    assert_eq!(error.payload_kind, Some("object"));
    assert_eq!(error.present_fields, Some(vec!["id", "method", "params"]));
    assert_eq!(error.request_id, None);
    assert_eq!(error.cause, None);
    assert_eq!(
        error.to_string(),
        "Codex App Server protocol operation 'route-wire-message' failed for method 'thread/start'."
    );
}

// protocol.test.ts:512
#[tokio::test]
async fn keeps_a_pending_request_alive_after_a_stray_stdout_line() {
    for stray in [
        "warning: codex shim update available",
        r#"{"unexpected":true}"#,
    ] {
        let (options, mut peer) = options();
        let transport = make_codex_app_server_patched_protocol(options);
        let params = json!({});
        let (response, ()) =
            tokio::join!(transport.request("thread/start", Some(&params)), async {
                peer.take().await;
                peer.send_text(&format!("{stray}\n"));
                peer.send(&json!({ "id": 1, "result": { "ok": true } }));
            });
        assert_eq!(
            response.unwrap(),
            Some(json!({ "ok": true })),
            "stray line: {stray}"
        );
    }
}

// protocol.test.ts:533
#[tokio::test]
async fn fails_pending_requests_when_stdout_is_only_stray_lines() {
    let (options, mut peer) = options();
    let transport = make_codex_app_server_patched_protocol(options);
    let params = json!({});
    let (response, ()) = tokio::join!(transport.request("thread/start", Some(&params)), async {
        peer.take().await;
        peer.send_text(&"not json\n".repeat(MAX_CONSECUTIVE_STRAY_LINES + 1));
    });
    let Err(CodexAppServerError::ProtocolParse(error)) = response else {
        panic!("Expected a protocol parse error");
    };
    assert_eq!(
        error.operation,
        CodexAppServerProtocolParseOperation::DecodeWireMessage
    );
}

#[tokio::test]
async fn logs_a_capped_stray_line_and_keeps_the_connection() {
    let long = "x".repeat(MAX_LOGGED_STRAY_LINE_CHARS + 50);
    let (stdio, mut peer) = in_memory_stdio();
    let logged = Arc::new(Mutex::new(Vec::new()));
    let log_error: LogError = {
        let logged = Arc::clone(&logged);
        Arc::new(move |message, annotations| {
            lock(&logged).push((message.to_owned(), annotations));
        })
    };
    let options = CodexAppServerPatchedProtocolOptions::new(stdio, log_error);
    let transport = make_codex_app_server_patched_protocol(options);
    let params = json!({});
    let (response, ()) = tokio::join!(transport.request("thread/start", Some(&params)), async {
        peer.take().await;
        peer.send_text(&format!("{long}\n"));
        peer.send(&json!({ "id": 1, "result": { "ok": true } }));
    });
    assert_eq!(response.unwrap(), Some(json!({ "ok": true })));
    let logged = lock(&logged);
    let (message, annotations) = logged.first().expect("the skipped line is logged");
    assert_eq!(
        message,
        "Skipped a Codex App Server stdout line that is not JSON-RPC"
    );
    let line = annotations["line"].as_str().unwrap();
    assert_eq!(line.chars().count(), MAX_LOGGED_STRAY_LINE_CHARS + 1);
    assert!(line.ends_with('…'));
    assert_eq!(annotations["lineLength"], json!(long.len()));
    assert_eq!(annotations["operation"], "decode-wire-message");
}

// :861
#[tokio::test]
async fn fails_pending_requests_when_input_ends_while_the_process_is_still_running() {
    let (mut options, mut peer) = options();
    options.termination_error = Some(pending().boxed());
    let transport = make_codex_app_server_patched_protocol(options);
    let ((response, waited), _output) = tokio::join!(
        async {
            let started = Instant::now();
            let response = transport.request("thread/read", None).await;
            (response, started.elapsed())
        },
        async move {
            peer.take().await;
            peer.end_input()
        }
    );
    assert_eq!(response, Err(CodexAppServerError::InputStreamEnded));
    assert!(waited >= Duration::from_millis(249), "{waited:?}");
}

// :939
#[tokio::test]
async fn does_not_report_normal_scope_shutdown_as_a_transport_failure() {
    let (mut options, mut peer) = options();
    let termination = on_termination(&mut options);
    let transport = make_codex_app_server_patched_protocol(options);
    tokio::select! {
        _ = transport.request("thread/read", None) => panic!("Nobody answers the request"),
        _ = peer.take() => {}
    }
    drop(transport);
    // The callback is dropped unused once the reader and the writer are gone.
    assert!(termination.await.is_err());
}

// :913 and :958, and the end of :663: the reader stops and later messages are ignored
#[tokio::test]
async fn fails_pending_requests_when_a_write_fails_while_input_stays_open() {
    let (stdio, peer) = in_memory_stdio();
    let mut options = CodexAppServerPatchedProtocolOptions::new(
        CodexAppServerStdio {
            stdin: stdio.stdin,
            stdout: Box::new(BrokenPipe),
        },
        no_log(),
    );
    let notifications = collect_notifications(&mut options);
    let termination = on_termination(&mut options);
    let transport = make_codex_app_server_patched_protocol(options);
    let failure = CodexAppServerError::transport(
        CodexAppServerTransportOperation::WriteOutputStream,
        "EPIPE",
    );
    assert_eq!(
        transport.request("thread/read", None).await,
        Err(failure.clone())
    );
    assert_eq!(termination.await.unwrap(), failure);
    assert_eq!(
        transport.request("thread/read", None).await,
        Err(failure.clone())
    );
    assert_eq!(transport.notify("initialized", None).await, Err(failure));

    peer.input.closed().await;
    assert!(peer.input.send(Vec::new()).is_err());
    assert!(lock(&notifications).is_empty());
}

// :995
#[tokio::test]
async fn reports_the_process_exit_when_a_write_fails_because_the_process_exited() {
    let (stdio, _peer) = in_memory_stdio();
    let mut options = CodexAppServerPatchedProtocolOptions::new(
        CodexAppServerStdio {
            stdin: stdio.stdin,
            stdout: Box::new(BrokenPipe),
        },
        no_log(),
    );
    options.termination_error = Some(ready(exit_error()).boxed());
    let transport = make_codex_app_server_patched_protocol(options);
    assert_eq!(
        transport.request("initialize", None).await,
        Err(exit_error())
    );
}

// :1027
#[tokio::test]
async fn reports_a_process_exit_that_follows_input_end() {
    let (mut options, peer) = options();
    let (exit, exited) = oneshot::channel();
    let (asked, was_asked) = oneshot::channel();
    options.termination_error = Some(
        async move {
            asked.send(()).unwrap();
            exited.await.unwrap()
        }
        .boxed(),
    );
    let termination = on_termination(&mut options);
    let _transport = make_codex_app_server_patched_protocol(options);
    let _output = peer.end_input();
    was_asked.await.unwrap();
    exit.send(exit_error()).unwrap();
    assert_eq!(termination.await.unwrap(), exit_error());
}

// packages/effect-codex-app-server/src/client.test.ts:214 (the reader's part)
#[tokio::test]
async fn a_dying_notification_handler_ends_the_protocol() {
    let (mut options, mut peer) = options();
    options.on_notification = Some(Arc::new(|_| ready(Err("Injected".to_owned())).boxed()));
    let transport = make_codex_app_server_patched_protocol(options);
    let (response, ()) = tokio::join!(transport.request("thread/read", None), async {
        peer.take().await;
        peer.send(&json!({ "method": "error" }));
        peer.send(&json!({ "id": 1, "result": {} }));
    });
    assert_eq!(
        response,
        Err(CodexAppServerError::transport(
            CodexAppServerTransportOperation::ReadInputStream,
            "Injected"
        ))
    );
    // The app-server's stdin closes, so it does not live on unread.
    assert_eq!(peer.output.next_line().await.unwrap(), None);
}

#[test]
fn a_full_raw_queue_drops_its_oldest_message() {
    let queue = SlidingQueue::new();
    for index in 0..=MAX_BUFFERED_RAW_MESSAGES {
        queue.offer(index);
    }
    assert_eq!(queue.take().now_or_never(), Some(1));
}
