#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

use std::process::Stdio;
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc};

use super::{AcpProcessExit, make_termination_error};
use crate::acp_connection::tests::{
    GatedWriter, channel_input, logging, observed_termination, open, within,
};
use crate::acp_connection::{
    AcpConnection, AcpConnectionOptions, AcpRpcError, AcpRpcId, read_stdout,
};
use crate::provider_acp::server_adapter::{AcpProtocolLogEvent, AcpProtocolLogging};
use crate::server_acp_session_router::AcpError;

fn text_id(id: &str) -> AcpRpcId {
    AcpRpcId::String(id.to_owned())
}

fn bad_input() -> AcpError {
    let mut error = AcpError::invalid_params("bad input");
    error.data = Some(json!({ "field": "name" }));
    error
}

/// Options that report written answers (`Ok`) and failed ones by request id.
fn observed_answers(
    options: AcpConnectionOptions,
) -> (
    AcpConnectionOptions,
    mpsc::UnboundedReceiver<Result<String, String>>,
) {
    let (written, answers) = mpsc::unbounded_channel();
    let failed = written.clone();
    let options = AcpConnectionOptions {
        on_outgoing_response: Some(Arc::new(move |id| {
            let _ = written.send(Ok(id));
            Box::pin(std::future::ready(()))
        })),
        on_outgoing_response_failure: Some(Arc::new(move |failure| {
            let _ = failed.send(Err(failure.request_id));
            Box::pin(std::future::ready(()))
        })),
        ..options
    };
    (options, answers)
}

// protocol.test.ts line 525
#[tokio::test]
async fn logs_outgoing_notifications_when_asked() {
    let (events, protocol_logging) = logging(false, true);
    let (connection, _requests, _peer) = open(AcpConnectionOptions {
        protocol_logging,
        ..AcpConnectionOptions::default()
    });
    connection
        .notify("session/cancel", json!({ "sessionId": "session-1" }))
        .await
        .unwrap();
    assert_eq!(
        *events.lock().unwrap(),
        [
            AcpProtocolLogEvent {
                direction: "outgoing",
                stage: "decoded",
                payload: json!({
                    "_tag": "Notification",
                    "tag": "session/cancel",
                    "payload": { "sessionId": "session-1" },
                }),
            },
            AcpProtocolLogEvent {
                direction: "outgoing",
                stage: "raw",
                payload: json!(
                    "{\"jsonrpc\":\"2.0\",\"method\":\"session/cancel\",\"params\":{\"sessionId\":\"session-1\"}}\n"
                ),
            },
        ]
    );
}

#[tokio::test]
async fn logs_both_directions_only_when_asked() {
    for enabled in [true, false] {
        let (events, protocol_logging) = logging(enabled, enabled);
        let (connection, _requests, mut peer) = open(AcpConnectionOptions {
            protocol_logging,
            ..AcpConnectionOptions::default()
        });
        let reply = connection
            .start_request("session/list", json!({}))
            .await
            .unwrap();
        let request = peer.recv().await;
        peer.send(&json!({ "jsonrpc": "2.0", "id": request["id"], "result": { "sessions": [] } }));
        within(reply.wait()).await.unwrap();
        let seen: Vec<_> = events
            .lock()
            .unwrap()
            .iter()
            .map(|event| (event.direction, event.stage, event.payload.clone()))
            .collect();
        if !enabled {
            assert!(seen.is_empty());
            continue;
        }
        let id = 1_u64 << 30;
        assert_eq!(
            seen,
            [
                (
                    "outgoing",
                    "decoded",
                    json!({ "_tag": "Request", "id": id, "tag": "session/list", "payload": {}, "headers": [] })
                ),
                (
                    "outgoing",
                    "raw",
                    json!(format!(
                        "{{\"jsonrpc\":\"2.0\",\"method\":\"session/list\",\"params\":{{}},\"id\":{id}}}\n"
                    ))
                ),
                (
                    "incoming",
                    "raw",
                    json!(format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"sessions\":[]}}}}\n"
                    ))
                ),
                (
                    "incoming",
                    "decoded",
                    json!([{
                        "_tag": "Exit",
                        "requestId": id,
                        "exit": { "_tag": "Success", "value": { "sessions": [] } },
                    }])
                ),
            ]
        );
    }
}

// protocol.test.ts line 753
#[tokio::test]
async fn keeps_application_error_data_in_extension_answers() {
    let (options, mut answers) = observed_answers(AcpConnectionOptions {
        on_ext_request: Some(Arc::new(|_, _, _| {
            Box::pin(std::future::ready(Err(bad_input())))
        })),
        ..AcpConnectionOptions::default()
    });
    let (_connection, _requests, mut peer) = open(options);
    peer.send(&json!({ "jsonrpc": "2.0", "id": "peer-1", "method": "x/test", "params": {} }));
    assert_eq!(
        peer.recv().await,
        json!({
            "jsonrpc": "2.0",
            "id": "peer-1",
            "error": { "code": -32602, "message": "bad input", "data": { "field": "name" } },
        })
    );
    assert_eq!(within(answers.recv()).await, Some(Ok("peer-1".to_owned())));
}

// protocol.test.ts line 787
#[tokio::test]
async fn completes_a_batch_with_successful_and_failed_answers() {
    let (options, mut answers) = observed_answers(AcpConnectionOptions {
        on_ext_request: Some(Arc::new(|method, _, _| {
            Box::pin(std::future::ready(if method == "x/success" {
                Ok(json!({ "ok": true }))
            } else {
                Err(bad_input())
            }))
        })),
        ..AcpConnectionOptions::default()
    });
    let (_connection, _requests, mut peer) = open(options);
    peer.send(&json!([
        { "jsonrpc": "2.0", "id": 0, "method": "x/success", "params": {} },
        { "jsonrpc": "2.0", "id": "peer-1", "method": "x/failure", "params": {} },
    ]));
    assert_eq!(
        peer.recv().await,
        json!([
            { "jsonrpc": "2.0", "id": 0, "result": { "ok": true } },
            {
                "jsonrpc": "2.0",
                "id": "peer-1",
                "error": { "code": -32602, "message": "bad input", "data": { "field": "name" } },
            },
        ])
    );
    assert_eq!(within(answers.recv()).await, Some(Ok("peer-1".to_owned())));
}

// protocol.test.ts line 823, the typed failure
#[tokio::test]
async fn writes_a_core_failure_as_a_standard_error() {
    let (connection, _requests, mut peer) = open(AcpConnectionOptions::default());
    let error = AcpRpcError {
        code: -32602,
        message: "bad input".to_owned(),
        data: Some(Value::Null),
    };
    connection
        .answer(&AcpRpcId::Number(0.into()), Err(error))
        .await
        .unwrap();
    assert_eq!(
        peer.line().await.unwrap(),
        r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32602,"message":"bad input","data":null}}"#
    );
}

// protocol.test.ts line 872
#[tokio::test]
async fn answers_a_panicking_extension_handler_as_an_internal_error() {
    let (_connection, _requests, mut peer) = open(AcpConnectionOptions {
        on_ext_request: Some(Arc::new(|_, _, _| panic!("cleanup bug"))),
        log_warning: Some(Arc::new(|_, _| {})),
        ..AcpConnectionOptions::default()
    });
    peer.send(&json!({
        "jsonrpc": "2.0",
        "id": 9,
        "method": "x/test",
        "params": { "hello": "world" },
        "headers": [],
    }));
    assert_eq!(
        peer.recv().await,
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "error": {
                "code": -32603,
                "message": "ACP extension request handler failed for method 'x/test'",
            },
        })
    );
}

#[tokio::test]
async fn answers_an_unknown_method_and_a_failing_handler() {
    let (_connection, _requests, mut peer) = open(AcpConnectionOptions::default());
    peer.send(&json!({ "jsonrpc": "2.0", "id": 1, "method": "x/none" }));
    assert_eq!(
        peer.recv().await["error"],
        json!({ "code": -32601, "message": "Method not found: x/none" })
    );

    let (_connection, _requests, mut peer) = open(AcpConnectionOptions {
        on_ext_request: Some(Arc::new(|_, _, _| {
            Box::pin(std::future::ready(Err(AcpError::transport(
                "private", "private",
            ))))
        })),
        ..AcpConnectionOptions::default()
    });
    peer.send(&json!({ "jsonrpc": "2.0", "id": 1, "method": "x/fails" }));
    assert_eq!(
        peer.recv().await["error"],
        json!({
            "code": -32603,
            "message": "ACP extension request handler failed for method 'x/fails'",
        })
    );
}

// protocol.test.ts line 904
#[tokio::test]
async fn keeps_a_zero_id_of_an_incoming_core_request() {
    let method = "session/request_permission";
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (connection, mut requests, mut peer) = open(AcpConnectionOptions {
        server_request_methods: [method.to_owned()].into(),
        on_incoming_request: Some({
            let seen = Arc::clone(&seen);
            Arc::new(move |request| {
                seen.lock()
                    .unwrap()
                    .push((request.request_id, request.method));
                Box::pin(std::future::ready(()))
            })
        }),
        ..AcpConnectionOptions::default()
    });
    let params = json!({
        "sessionId": "session-1",
        "title": "Allow mock action",
        "subject": {
            "type": "tool_call",
            "toolCall": { "toolCallId": "tool-1", "title": "Allow mock action" },
        },
        "options": [{ "optionId": "allow", "name": "Allow", "kind": "allow_once" }],
    });
    peer.send(&json!({
        "jsonrpc": "2.0",
        "id": 0,
        "method": method,
        "params": params,
        "headers": [],
    }));
    let request = within(requests.recv()).await.unwrap();
    assert_eq!(request.id, AcpRpcId::Number(0.into()));
    assert_eq!(request.method, method);
    assert_eq!(request.params, params);
    assert_eq!(
        *seen.lock().unwrap(),
        [("$t3:jsonrpc:number:0".to_owned(), method.to_owned())]
    );

    let result = json!({ "outcome": { "outcome": "selected", "optionId": "allow" } });
    connection
        .answer(&request.id, Ok(result.clone()))
        .await
        .unwrap();
    assert_eq!(
        peer.recv().await,
        json!({ "jsonrpc": "2.0", "id": 0, "result": result })
    );
}

// protocol.test.ts lines 987 (without the encoding failure: every `Value` encodes) and 1023
#[tokio::test]
async fn reports_an_answer_only_after_the_write_completes() {
    let (options, mut answers) = observed_answers(AcpConnectionOptions::default());
    let (_input, stdout) = channel_input();
    let (writer, started, release) = GatedWriter::new();
    let (connection, _requests) = AcpConnection::connect_with(stdout, writer, options);
    let id = text_id("held-write");
    let mut sent = Box::pin(connection.answer(&id, Ok(json!({ "ok": true }))));
    assert!(sent.as_mut().now_or_never().is_none());
    within(started).await.unwrap();
    assert!(sent.as_mut().now_or_never().is_none());
    assert!(answers.try_recv().is_err());
    release.send(true).unwrap();
    within(sent).await.unwrap();
    assert_eq!(answers.try_recv(), Ok(Ok("held-write".to_owned())));
}

// protocol.test.ts line 1062
#[tokio::test]
async fn fails_current_queued_and_future_answers_when_the_writer_fails() {
    let (options, mut answers) = observed_answers(AcpConnectionOptions::default());
    let (options, mut terminations) = observed_termination(options);
    let (_input, stdout) = channel_input();
    let (writer, started, release) = GatedWriter::new();
    let (connection, _requests) = AcpConnection::connect_with(stdout, writer, options);
    let ids = ["current", "queued", "future"].map(text_id);
    let mut current = Box::pin(connection.answer(&ids[0], Ok(json!({}))));
    assert!(current.as_mut().now_or_never().is_none());
    within(started).await.unwrap();
    let mut queued = Box::pin(connection.answer(&ids[1], Ok(json!({}))));
    assert!(queued.as_mut().now_or_never().is_none());
    release.send(false).unwrap();

    let error = within(terminations.recv()).await.unwrap();
    assert_eq!(error.tag(), "AcpTransportError");
    assert_eq!(
        error.to_string(),
        "ACP transport operation failed: Failed to write an outgoing ACP message."
    );
    assert_eq!(within(current).await, Err(error.clone()));
    assert_eq!(within(queued).await, Err(error.clone()));
    assert_eq!(
        within(connection.answer(&ids[2], Ok(json!({})))).await,
        Err(error)
    );
    for id in ["current", "queued", "future"] {
        assert_eq!(within(answers.recv()).await, Some(Err(id.to_owned())));
    }
    assert!(terminations.try_recv().is_err());
}

#[tokio::test]
async fn a_failed_write_ends_the_connection_with_the_exit_reason() {
    let (options, mut terminations) = observed_termination(AcpConnectionOptions {
        termination_error: Some(Arc::new(|| {
            let exit = AcpProcessExit {
                code: None,
                signal: Some("SIGKILL".to_owned()),
            };
            Box::pin(make_termination_error(
                Some(42),
                std::future::ready(Ok(exit)),
            ))
        })),
        ..AcpConnectionOptions::default()
    });
    let (_input, stdout) = channel_input();
    let (writer, _started, release) = GatedWriter::new();
    release.send(false).unwrap();
    let (connection, _requests) = AcpConnection::connect_with(stdout, writer, options);
    let reply = connection
        .start_request("session/prompt", json!({}))
        .await
        .unwrap();
    let error = within(reply.wait()).await.unwrap_err();
    assert_eq!(error.tag(), "AcpProcessExitedError");
    assert_eq!(error.details.signal.as_deref(), Some("SIGKILL"));
    assert_eq!(error.details.pid, Some(42));
    assert_eq!(within(terminations.recv()).await, Some(error));
    assert!(terminations.try_recv().is_err());
}

// protocol.test.ts line 1114
#[tokio::test]
async fn rejects_an_answer_when_the_writer_closes_before_it_is_queued() {
    let (admitted, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (options, mut answers) = observed_answers(AcpConnectionOptions {
        protocol_logging: held_raw_logging(&admitted, &release),
        ..AcpConnectionOptions::default()
    });
    let (connection, _requests, mut peer) = open(options);
    let send = |id: &'static str| {
        let connection = connection.clone();
        tokio::spawn(async move { connection.answer(&text_id(id), Ok(json!({}))).await })
    };
    let waiting = send("admitted");
    within(admitted.notified()).await;
    within(connection.shutdown()).await;
    release.notify_one();
    assert!(within(waiting).await.unwrap().is_err());
    assert!(within(send("future")).await.unwrap().is_err());
    for id in ["admitted", "future"] {
        assert_eq!(within(answers.recv()).await, Some(Err(id.to_owned())));
    }
    assert_eq!(peer.line().await, None);
}

/// Reports the first raw outgoing message and holds it until released.
fn held_raw_logging(admitted: &Arc<Notify>, release: &Arc<Notify>) -> AcpProtocolLogging {
    let (admitted, release) = (Arc::clone(admitted), Arc::clone(release));
    AcpProtocolLogging {
        log_incoming: None,
        log_outgoing: Some(true),
        logger: Some(Arc::new(move |event| {
            let (admitted, release) = (Arc::clone(&admitted), Arc::clone(&release));
            Box::pin(async move {
                if event.stage == "raw" {
                    admitted.notify_one();
                    release.notified().await;
                }
            })
        })),
    }
}

// protocol.test.ts line 1158
#[tokio::test]
async fn drops_answers_with_a_request_id_that_is_no_number() {
    let (connection, _requests, peer) = open(AcpConnectionOptions::default());
    peer.send(&json!({ "jsonrpc": "2.0", "id": "skills-reload", "result": { "reloaded": true } }));
    peer.send(&json!({ "jsonrpc": "2.0", "method": "x/after", "params": {} }));
    let received = within(connection.raw_notifications().next()).await.unwrap();
    assert_eq!(received.method(), "x/after");
    assert!(connection.is_active());
}

// protocol.test.ts line 1213
#[tokio::test]
async fn a_dropped_request_sends_nothing_and_ignores_its_late_answer() {
    let (connection, _requests, mut peer) = open(AcpConnectionOptions::default());
    let reply = connection
        .start_ext_request("x/test", json!({ "hello": "world" }))
        .await
        .unwrap();
    assert_eq!(
        peer.recv().await,
        json!({ "jsonrpc": "2.0", "id": 1, "method": "x/test", "params": { "hello": "world" } })
    );
    drop(reply);
    peer.send(&json!({ "jsonrpc": "2.0", "id": 1, "result": { "ok": true } }));
    peer.send(&json!({ "jsonrpc": "2.0", "method": "x/after", "params": {} }));
    within(connection.raw_notifications().next()).await.unwrap();
    assert!(connection.is_active());
    connection.notify("x/next", json!({})).await.unwrap();
    assert_eq!(peer.recv().await["method"], "x/next");
}

#[tokio::test]
async fn a_queued_prompt_reaches_the_agent_before_a_later_cancel() {
    let (connection, _requests, mut peer) = open(AcpConnectionOptions::default());
    let prompt = connection
        .start_request("session/prompt", json!({}))
        .await
        .unwrap();
    connection
        .notify("session/cancel", json!({}))
        .await
        .unwrap();
    let sent = peer.recv().await;
    assert_eq!(sent["method"], "session/prompt");
    assert_eq!(sent["id"], json!(1_u64 << 30));
    assert_eq!(prompt.id(), 1 << 30);
    assert_eq!(peer.recv().await["method"], "session/cancel");
}

// protocol.test.ts line 1266
#[tokio::test]
async fn fails_pending_and_later_requests_when_input_ends_before_the_process_exits() {
    let (options, mut terminations) = observed_termination(AcpConnectionOptions {
        termination_error: Some(Arc::new(|| Box::pin(std::future::pending()))),
        ..AcpConnectionOptions::default()
    });
    let (connection, _requests, mut peer) = open(options);
    let pending = connection
        .start_ext_request("x/test", json!({ "hello": "world" }))
        .await
        .unwrap();
    peer.recv().await;
    peer.send_bytes("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":");
    peer.end_input();

    let error = within(terminations.recv()).await.unwrap();
    assert_eq!(error.tag(), "AcpInputStreamEndedError");
    assert_eq!(within(pending.wait()).await, Err(error.clone()));
    let later = connection
        .start_ext_request("x/test", json!({ "hello": "later" }))
        .await;
    assert_eq!(later.err(), Some(error.clone()));
    let notified = connection
        .send_notification("session/cancel", json!({ "sessionId": "session-1" }))
        .await;
    assert_eq!(notified, Err(error));
}

// protocol.test.ts line 1297
#[tokio::test]
async fn takes_a_last_answer_without_a_trailing_newline() {
    let (connection, _requests, mut peer) = open(AcpConnectionOptions::default());
    let pending = connection
        .start_ext_request("x/test", json!({ "hello": "world" }))
        .await
        .unwrap();
    peer.recv().await;
    peer.send_bytes(r#"{"jsonrpc":"2.0","id":1,"result":{"ok":true}}"#);
    peer.end_input();
    assert_eq!(within(pending.wait()).await, Ok(json!({ "ok": true })));
}

/// A connection to a shell that runs `script`.
fn connect_shell(script: &str) -> (AcpConnection, mpsc::UnboundedReceiver<AcpError>) {
    let (shell, flag) = if cfg!(windows) {
        ("cmd", "/c")
    } else {
        ("sh", "-c")
    };
    let mut child = Command::new(shell)
        .args([flag, script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = child.id().map(i64::from);
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let child = Arc::new(AsyncMutex::new(child));
    let (options, terminations) = observed_termination(AcpConnectionOptions {
        termination_error: Some(Arc::new(move || {
            let child = Arc::clone(&child);
            Box::pin(make_termination_error(pid, async move {
                child.lock().await.wait().await.map(AcpProcessExit::from)
            }))
        })),
        ..AcpConnectionOptions::default()
    });
    let (connection, _requests) = AcpConnection::connect_with(read_stdout(stdout), stdin, options);
    (connection, terminations)
}

// protocol.test.ts line 1318
#[tokio::test]
async fn reports_the_real_exit_code_when_the_input_ends() {
    let (connection, mut terminations) = connect_shell("exit 7");
    let error = within(terminations.recv()).await.unwrap();
    assert_eq!(error.tag(), "AcpProcessExitedError");
    assert_eq!(error.details.exit_code, Some(7));
    assert_eq!(connection.closed_error().await, error);
}

// protocol.test.ts line 1351
#[tokio::test]
async fn ending_the_output_on_purpose_is_no_transport_failure() {
    let (options, mut terminations) = observed_termination(AcpConnectionOptions::default());
    let (connection, _requests, mut peer) = open(options);
    connection.notify("x/last", json!({})).await.unwrap();
    connection.end_output();
    assert_eq!(peer.recv().await["method"], "x/last");
    assert_eq!(peer.line().await, None);
    assert!(terminations.try_recv().is_err());
    assert!(connection.is_active());
    let error = connection
        .send_notification("x/late", json!({}))
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "ACP transport operation failed: The ACP output queue was closed before accepting a notification."
    );
}

// protocol.test.ts line 1375
#[tokio::test]
async fn a_bad_line_is_the_only_end_even_when_the_process_exits() {
    let (connection, mut terminations) = connect_shell(if cfg!(windows) {
        "echo {not-json}& exit 23"
    } else {
        "echo '{not-json}'; exit 23"
    });
    let error = within(terminations.recv()).await.unwrap();
    assert_eq!(error.tag(), "AcpProtocolParseError");
    // The options, and the sender in them, are gone once every task is done.
    drop(connection);
    assert_eq!(within(terminations.recv()).await, None);
}

// protocol.test.ts line 1408
#[tokio::test]
async fn rejects_a_message_if_the_connection_ends_while_its_logger_runs() {
    for request in [true, false] {
        let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let (options, mut terminations) = observed_termination(AcpConnectionOptions {
            protocol_logging: held_raw_logging(&started, &release),
            ..AcpConnectionOptions::default()
        });
        let (connection, _requests, mut peer) = open(options);
        let sender = connection.clone();
        let send = tokio::spawn(async move {
            if request {
                sender
                    .start_ext_request("x/test", json!({ "hello": "world" }))
                    .await
                    .map(drop)
            } else {
                sender
                    .send_notification("session/cancel", json!({ "sessionId": "session-1" }))
                    .await
            }
        });
        within(started.notified()).await;
        peer.end_input();
        let error = within(terminations.recv()).await.unwrap();
        release.notify_one();
        assert_eq!(within(send).await.unwrap(), Err(error));
        drop(connection);
        assert_eq!(peer.line().await, None);
    }
}

// _internal/stdio.test.ts line 10
#[tokio::test]
async fn keeps_the_pid_and_the_cause_of_an_unreadable_exit_status() {
    let cause = "private process diagnostics";
    let error = make_termination_error(Some(42), async { Err(std::io::Error::other(cause)) }).await;
    assert_eq!(error.tag(), "AcpTransportError");
    assert_eq!(error.details.pid, Some(42));
    assert_eq!(error.cause.as_deref(), Some(cause));
    assert_eq!(
        error.to_string(),
        "ACP transport operation read-process-exit-status failed."
    );
}

#[cfg(unix)]
#[test]
fn an_exit_status_keeps_code_and_signal() {
    use std::os::unix::process::ExitStatusExt;
    let killed = AcpProcessExit::from(std::process::ExitStatus::from_raw(9));
    assert_eq!(killed.signal.as_deref(), Some("SIGKILL"));
    assert_eq!(killed.code, None);
    let failed = AcpProcessExit::from(std::process::ExitStatus::from_raw(3 << 8));
    assert_eq!((failed.code, failed.signal), (Some(3), None));
}
