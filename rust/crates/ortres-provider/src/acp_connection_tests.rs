#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use std::{error::Error, io, time::Duration};

use futures::{FutureExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use super::{
    AcpConnection, AcpConnectionError, AcpConnectionOptions, AcpIncoming, AcpIncomingNotification,
    AcpRpcError, AcpRpcId, AcpServerRequest, LineDecoder,
};
use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpStdout;
use crate::provider_acp::server_adapter::{AcpProtocolLogEvent, AcpProtocolLogging};
use crate::server_acp_session_router::AcpError;

struct Agent {
    input: BufReader<ReadHalf<DuplexStream>>,
    output: WriteHalf<DuplexStream>,
}

impl Agent {
    async fn recv(&mut self) -> Result<Value, Box<dyn Error>> {
        let mut line = String::new();
        self.input.read_line(&mut line).await?;
        assert!(line.ends_with('\n'));
        Ok(serde_json::from_str(&line)?)
    }

    async fn send(&mut self, frame: Value) -> Result<(), Box<dyn Error>> {
        self.output.write_all(frame.to_string().as_bytes()).await?;
        self.output.write_all(b"\n").await?;
        Ok(())
    }
}

fn connect() -> (AcpConnection, mpsc::Receiver<AcpIncoming>, Agent) {
    let (client, agent) = tokio::io::duplex(4096);
    let (stdout, stdin) = tokio::io::split(client);
    let (connection, events) = AcpConnection::connect(stdout, stdin);
    let (input, output) = tokio::io::split(agent);
    (
        connection,
        events,
        Agent {
            input: BufReader::new(input),
            output,
        },
    )
}

#[tokio::test]
async fn requests_match_out_of_order_responses() -> Result<(), Box<dyn Error>> {
    timeout(Duration::from_secs(5), async {
        let (connection, _events, mut agent) = connect();
        let client = async {
            let (first, second) = tokio::join!(
                connection.request("_first", json!({"value": 1})),
                connection.request("_second", json!({"value": 2})),
            );
            assert_eq!(first?, json!(1));
            assert_eq!(second?, json!(2));
            Ok::<_, Box<dyn Error>>(())
        };
        let peer = async {
            let first = agent.recv().await?;
            let second = agent.recv().await?;
            assert_ne!(first["id"], second["id"]);
            for request in [second, first] {
                assert_eq!(request["jsonrpc"], "2.0");
                let expected = if request["method"] == "_first" { 1 } else { 2 };
                assert_eq!(request["params"]["value"], expected);
                agent
                    .send(json!({"jsonrpc":"2.0","id":request["id"],"result":expected}))
                    .await?;
            }
            Ok::<_, Box<dyn Error>>(())
        };
        tokio::try_join!(client, peer)?;
        Ok::<_, Box<dyn Error>>(())
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn routes_notifications_and_responds_to_agent_requests() -> Result<(), Box<dyn Error>> {
    timeout(Duration::from_secs(5), async {
        let (connection, mut events, mut agent) = connect();
        agent.send(json!({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hello"}}
        }})).await?;
        let Some(AcpIncoming::Notification { method, params }) = events.recv().await else {
            return Err("expected notification".into());
        };
        assert_eq!(method, "session/update");
        assert_eq!(params["update"]["content"]["text"], "hello");

        for (id, result) in [
            (json!("7"), Ok(json!({"accepted":true}))),
            (json!(7), Err(AcpRpcError { code: -32601, message: "Method not found".to_owned(), data: None })),
        ] {
            agent.send(json!({"jsonrpc":"2.0","id":id,"method":"_request","params":{"test":true}})).await?;
            let Some(AcpIncoming::Request { id: request_id, method, params }) = events.recv().await else {
                return Err("expected agent request".into());
            };
            assert_eq!(method, "_request");
            assert_eq!(params, json!({"test":true}));
            assert_eq!(request_id, serde_json::from_value::<AcpRpcId>(id.clone())?);
            connection.respond(request_id, result.clone()).await?;
            let response = agent.recv().await?;
            assert_eq!(response["id"], id);
            match result {
                Ok(result) => assert_eq!(response["result"], result),
                Err(error) => assert_eq!(response["error"]["code"], error.code),
            }
        }
        connection.notify("session/cancel", json!({"sessionId":"s"})).await?;
        assert_eq!(agent.recv().await?, json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"s"}}));
        Ok::<_, Box<dyn Error>>(())
    }).await??;
    Ok(())
}

#[tokio::test]
async fn stdout_eof_fails_all_pending_and_future_requests() -> Result<(), Box<dyn Error>> {
    timeout(Duration::from_secs(5), async {
        let (connection, mut events, mut agent) = connect();
        let client = async {
            let (first, second) = tokio::join!(
                connection.request("_first", Value::Null),
                connection.request("_second", Value::Null),
            );
            assert_eq!(first, Err(AcpConnectionError::Closed));
            assert_eq!(second, Err(AcpConnectionError::Closed));
            assert_eq!(
                connection.request("_later", Value::Null).await,
                Err(AcpConnectionError::Closed)
            );
            assert_eq!(events.recv().await, None);
            Ok::<_, Box<dyn Error>>(())
        };
        let peer = async {
            agent.recv().await?;
            agent.recv().await?;
            agent.output.shutdown().await?;
            Ok::<_, Box<dyn Error>>(())
        };
        tokio::try_join!(client, peer)?;
        Ok::<_, Box<dyn Error>>(())
    })
    .await??;
    Ok(())
}

pub(crate) async fn within<T>(future: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(20), future)
        .await
        .expect("the connection did not get there in time")
}

/// The agent's side of an in-memory connection.
pub(crate) struct Peer {
    input: Option<mpsc::UnboundedSender<Vec<u8>>>,
    output: Lines<BufReader<DuplexStream>>,
}

impl Peer {
    pub(crate) fn send_bytes(&self, bytes: impl Into<Vec<u8>>) {
        self.input
            .as_ref()
            .expect("input is open")
            .send(bytes.into())
            .expect("the connection reads");
    }

    pub(crate) fn send(&self, frame: &Value) {
        self.send_bytes(format!("{frame}\n"));
    }

    pub(crate) fn end_input(&mut self) {
        self.input = None;
    }

    /// The next line the connection wrote, `None` once it closed the output.
    pub(crate) async fn line(&mut self) -> Option<String> {
        within(self.output.next_line()).await.expect("output reads")
    }

    pub(crate) async fn recv(&mut self) -> Value {
        serde_json::from_str(&self.line().await.expect("a line")).expect("JSON")
    }
}

pub(crate) fn channel_input() -> (mpsc::UnboundedSender<Vec<u8>>, AcpStdout) {
    let (sender, receiver) = mpsc::unbounded_channel::<Vec<u8>>();
    let input = futures::stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|chunk| (Ok(chunk), receiver))
    });
    (sender, input.boxed())
}

/// The connection's input and output, with the agent at their other end.
pub(crate) fn pipes() -> (AcpStdout, DuplexStream, Peer) {
    let (input, stdout) = channel_input();
    let (stdin, output) = tokio::io::duplex(1024 * 1024);
    let peer = Peer {
        input: Some(input),
        output: BufReader::new(output).lines(),
    };
    (stdout, stdin, peer)
}

pub(crate) fn open(
    options: AcpConnectionOptions,
) -> (
    AcpConnection,
    mpsc::UnboundedReceiver<AcpServerRequest>,
    Peer,
) {
    let (stdout, stdin, peer) = pipes();
    let (connection, requests) = AcpConnection::connect_with(stdout, stdin, options);
    (connection, requests, peer)
}

/// Reports the first write, then holds every write until released with its result.
pub(crate) struct GatedWriter {
    started: Option<oneshot::Sender<()>>,
    release: oneshot::Receiver<bool>,
    accepts: Option<bool>,
}

impl GatedWriter {
    pub(crate) fn new() -> (Self, oneshot::Receiver<()>, oneshot::Sender<bool>) {
        let (started, on_start) = oneshot::channel();
        let (release_sender, release) = oneshot::channel();
        let writer = Self {
            started: Some(started),
            release,
            accepts: None,
        };
        (writer, on_start, release_sender)
    }
}

impl AsyncWrite for GatedWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        if let Some(started) = self.started.take() {
            let _ = started.send(());
        }
        if self.accepts.is_none() {
            let accepts = ready!(self.release.poll_unpin(context)).unwrap_or(false);
            self.accepts = Some(accepts);
        }
        Poll::Ready(match self.accepts {
            Some(true) => Ok(bytes.len()),
            _ => Err(io::Error::other("stdout failed")),
        })
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

pub(crate) type Events = Arc<Mutex<Vec<AcpProtocolLogEvent>>>;

pub(crate) fn logging(incoming: bool, outgoing: bool) -> (Events, AcpProtocolLogging) {
    let events = Events::default();
    let sink = Arc::clone(&events);
    let logging = AcpProtocolLogging {
        log_incoming: Some(incoming),
        log_outgoing: Some(outgoing),
        logger: Some(Arc::new(move |event| {
            sink.lock().unwrap().push(event);
            Box::pin(std::future::ready(()))
        })),
    };
    (events, logging)
}

/// Options whose termination is sent to the receiver.
pub(crate) fn observed_termination(
    options: AcpConnectionOptions,
) -> (AcpConnectionOptions, mpsc::UnboundedReceiver<AcpError>) {
    let (sender, terminations) = mpsc::unbounded_channel();
    let options = AcpConnectionOptions {
        on_termination: Some(Arc::new(move |error| {
            let _ = sender.send(error);
            Box::pin(std::future::ready(()))
        })),
        ..options
    };
    (options, terminations)
}

fn handled_indexes(
    options: AcpConnectionOptions,
) -> (AcpConnectionOptions, mpsc::UnboundedReceiver<u64>) {
    let (sender, handled) = mpsc::unbounded_channel();
    let options = AcpConnectionOptions {
        on_notification: Some(Arc::new(move |notification| {
            let _ = sender.send(index_of(&notification));
            Box::pin(std::future::ready(Ok(())))
        })),
        ..options
    };
    (options, handled)
}

fn index_of(notification: &AcpIncomingNotification) -> u64 {
    notification.params()["index"].as_u64().expect("an index")
}

const MIB: usize = 1024 * 1024;

fn large_notification(index: u64, text_length: usize) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "x/large",
        "params": { "index": index, "text": "x".repeat(text_length) },
    })
}

fn plan_update() -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": { "sessionId": "session-1", "update": { "sessionUpdate": "plan", "entries": [] } },
    })
}

// protocol.test.ts line 93
#[tokio::test]
async fn emits_exact_notifications_and_decodes_updates_and_elicitation_completion() {
    let (connection, _requests, mut peer) = open(AcpConnectionOptions::default());
    let notifications = connection.raw_notifications();
    connection
        .notify("session/cancel", json!({ "sessionId": "session-1" }))
        .await
        .unwrap();
    assert_eq!(
        peer.line().await.unwrap(),
        r#"{"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"session-1"}}"#
    );

    let update = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "session-1",
            "update": {
                "sessionUpdate": "plan",
                "entries": [
                    { "content": "Inspect repository", "priority": "high", "status": "in_progress" },
                ],
            },
        },
    });
    let completion = json!({
        "jsonrpc": "2.0",
        "method": "elicitation/complete",
        "params": { "elicitationId": "elicitation-1" },
    });
    let cancelled_tool = json!({
        "sessionId": "session-1",
        "update": {
            "sessionUpdate": "tool_call_update",
            "toolCallId": "cancelled-tool",
            "status": "failed",
            "command_result": {
                "exit_code": null,
                "signal": null,
                "timed_out": false,
                "termination_indeterminate": true,
            },
        },
    });
    let update = format!("{update}\n");
    let wire = format!(
        "{update}{completion}\n{}\n",
        json!({ "jsonrpc": "2.0", "method": "session/update", "params": cancelled_tool })
    );
    // Frames split across reads, with one read ending one frame and starting the next.
    let mut start = 0;
    for end in [10, update.len() + 10, wire.len()] {
        peer.send_bytes(&wire.as_bytes()[start..end]);
        start = end;
    }

    let first = within(notifications.next()).await.unwrap();
    assert!(matches!(
        *first,
        AcpIncomingNotification::SessionUpdate { .. }
    ));
    let second = within(notifications.next()).await.unwrap();
    assert!(matches!(
        *second,
        AcpIncomingNotification::ElicitationComplete { .. }
    ));
    let third = within(notifications.next()).await.unwrap();
    assert_eq!(third.params(), &cancelled_tool);
}

// protocol.test.ts line 191
#[tokio::test]
async fn keeps_only_recent_raw_notifications_after_their_callbacks_run() {
    let (options, mut handled) = handled_indexes(AcpConnectionOptions::default());
    let (connection, _requests, peer) = open(options);
    let mut lines = String::new();
    for index in 0..64 {
        let frame =
            json!({ "jsonrpc": "2.0", "method": "x/performance", "params": { "index": index } });
        lines.push_str(&format!("{frame}\n"));
    }
    peer.send_bytes(lines);
    for index in 0..64 {
        assert_eq!(within(handled.recv()).await, Some(index));
    }
    let notifications = connection.raw_notifications();
    for index in 32..64 {
        assert_eq!(
            index_of(&within(notifications.next()).await.unwrap()),
            index
        );
    }
    assert!(notifications.next().now_or_never().is_none());
}

// protocol.test.ts line 226
#[tokio::test]
async fn keeps_the_newest_unread_notifications_that_fit_in_16_mi_characters() {
    let (options, mut handled) = handled_indexes(AcpConnectionOptions::default());
    let (connection, _requests, peer) = open(options);
    for index in 0..10 {
        peer.send(&large_notification(index, 3 * MIB));
        assert_eq!(within(handled.recv()).await, Some(index));
    }
    let notifications = connection.raw_notifications();
    for index in 5..10 {
        assert_eq!(
            index_of(&within(notifications.next()).await.unwrap()),
            index
        );
    }
}

// protocol.test.ts line 251
#[tokio::test]
async fn keeps_a_single_unread_notification_that_alone_exceeds_the_budget() {
    let (options, mut handled) = handled_indexes(AcpConnectionOptions::default());
    let (connection, _requests, peer) = open(options);
    peer.send(&large_notification(0, 1));
    within(handled.recv()).await;
    peer.send(&large_notification(1, 17 * MIB));
    within(handled.recv()).await;
    let retained = within(connection.raw_notifications().next()).await.unwrap();
    assert_eq!(index_of(&retained), 1);
}

// protocol.test.ts line 272
#[tokio::test]
async fn evicts_unread_notifications_while_a_slow_reader_handles_an_earlier_one() {
    let (options, mut handled) = handled_indexes(AcpConnectionOptions::default());
    let (connection, _requests, peer) = open(options);
    let notifications = connection.raw_notifications();
    let mut read = Vec::new();
    for (index, length) in [(1, 6 * MIB), (2, 6 * MIB)] {
        peer.send(&large_notification(index, length));
        within(handled.recv()).await;
    }
    read.push(index_of(&within(notifications.next()).await.unwrap()));
    // Notification 2 is still unread, so 3 and 4 push it past the budget.
    for (index, length) in [(3, 6 * MIB), (4, 6 * MIB), (5, 1)] {
        peer.send(&large_notification(index, length));
        within(handled.recv()).await;
    }
    for _ in 0..3 {
        read.push(index_of(&within(notifications.next()).await.unwrap()));
    }
    assert_eq!(read, [1, 3, 4, 5]);
}

// protocol.test.ts line 314
#[tokio::test]
async fn delivers_every_raw_notification_to_a_reader_that_keeps_up_then_ends() {
    let (connection, _requests, mut peer) = open(AcpConnectionOptions::default());
    let notifications = connection.raw_notifications();
    for index in 0..10 {
        peer.send(&large_notification(index, 3 * MIB));
        assert_eq!(
            index_of(&within(notifications.next()).await.unwrap()),
            index
        );
    }
    peer.end_input();
    assert_eq!(within(notifications.next()).await, None);
}

// protocol.test.ts line 340
#[tokio::test]
async fn ends_the_raw_notifications_when_the_connection_closes() {
    let (options, mut terminations) = observed_termination(AcpConnectionOptions::default());
    let (connection, _requests, _peer) = open(options);
    let notifications = connection.raw_notifications();
    let reader = tokio::spawn(async move { notifications.next().await });
    within(connection.shutdown()).await;
    assert_eq!(within(reader).await.unwrap(), None);
    assert_eq!(connection.closed().await, AcpConnectionError::Closed);
    assert!(terminations.try_recv().is_err());
}

#[tokio::test]
async fn dropping_the_last_handle_ends_the_connection() {
    let (connection, _requests, mut peer) = open(AcpConnectionOptions::default());
    let notifications = connection.raw_notifications();
    drop(connection);
    assert_eq!(within(notifications.next()).await, None);
    assert_eq!(peer.line().await, None);
}

// protocol.test.ts line 356
#[tokio::test]
async fn keeps_the_ended_backlog_when_notifications_arrive_after_termination() {
    let (options, mut handled) = handled_indexes(AcpConnectionOptions::default());
    let (options, mut terminations) = observed_termination(options);
    let (input, stdout) = channel_input();
    let (writer, _started, release) = GatedWriter::new();
    release.send(false).unwrap();
    let (connection, _requests) = AcpConnection::connect_with(stdout, writer, options);
    let deliver = |index: u64| {
        let frame = json!({ "jsonrpc": "2.0", "method": "x/late", "params": { "index": index } });
        input.send(format!("{frame}\n").into_bytes()).unwrap();
    };
    for index in 0..32 {
        deliver(index);
        assert_eq!(within(handled.recv()).await, Some(index));
    }
    // A failed write ends the connection while the reader keeps running.
    let _ = connection.notify("x/fail", json!({})).await;
    within(terminations.recv()).await.unwrap();
    deliver(32);
    assert_eq!(within(handled.recv()).await, Some(32));

    let notifications = connection.raw_notifications();
    let mut retained = Vec::new();
    while let Some(notification) = within(notifications.next()).await {
        retained.push(index_of(&notification));
    }
    assert_eq!(retained, (0..32).collect::<Vec<u64>>());
}

// protocol.test.ts line 402
#[tokio::test]
async fn drops_a_session_update_that_fails_to_decode_and_keeps_reading() {
    let secret = "acp-core-notification-secret-sentinel";
    let (events, protocol_logging) = logging(true, false);
    let warnings = Arc::new(Mutex::new(Vec::new()));
    let transforms = Arc::new(Mutex::new(0));
    let (options, mut terminations) = observed_termination(AcpConnectionOptions {
        protocol_logging,
        log_warning: Some({
            let warnings = Arc::clone(&warnings);
            Arc::new(move |message, annotations| {
                warnings
                    .lock()
                    .unwrap()
                    .push((message.to_owned(), annotations));
            })
        }),
        transform_session_update: Some({
            let transforms = Arc::clone(&transforms);
            Arc::new(move |update| {
                *transforms.lock().unwrap() += 1;
                update
            })
        }),
        ..AcpConnectionOptions::default()
    });
    let (connection, _requests, peer) = open(options);
    let send = |params: &Value| {
        peer.send(&json!({ "jsonrpc": "2.0", "method": "session/update", "params": params }));
    };
    let malformed = json!({
        "sessionId": "session-1",
        "update": { "sessionUpdate": "usage_update", "cost": { "amount": 1, "currency": secret } },
    });
    let valid = json!({
        "sessionId": "session-1",
        "update": { "sessionUpdate": "usage_update", "used": 10, "size": 100 },
    });
    send(&malformed);
    send(&malformed);
    send(&valid);

    let received = within(connection.raw_notifications().next()).await.unwrap();
    assert_eq!(
        *received,
        AcpIncomingNotification::SessionUpdate { params: valid }
    );
    assert!(terminations.try_recv().is_err());
    assert!(connection.is_active());
    assert_eq!(*transforms.lock().unwrap(), 1);

    let failed: Vec<Value> = events
        .lock()
        .unwrap()
        .iter()
        .filter(|event| event.stage == "decode_failed")
        .map(|event| event.payload.clone())
        .collect();
    assert_eq!(failed.len(), 2);
    assert_eq!(failed[0]["operation"], "decode-notification-payload");
    assert_eq!(failed[0]["method"], "session/update");
    let warnings = warnings.lock().unwrap();
    assert_eq!(warnings.len(), 1);
    for diagnostics in [&failed[0], &warnings[0].1] {
        let summary = diagnostics["issueSummary"].as_str().unwrap();
        assert!(summary.contains("update.used missing"), "{summary}");
    }
    assert!(!format!("{failed:?}{warnings:?}").contains(secret));
}

// protocol.test.ts line 489
#[tokio::test]
async fn terminates_when_a_callback_on_the_reader_panics() {
    let (options, mut terminations) = observed_termination(AcpConnectionOptions {
        transform_session_update: Some(Arc::new(|_| panic!("normalizer bug"))),
        ..AcpConnectionOptions::default()
    });
    let (_connection, _requests, peer) = open(options);
    peer.send(&plan_update());
    let error = within(terminations.recv()).await.unwrap();
    assert_eq!(error.tag(), "AcpTransportError");
    assert_eq!(error.operation.as_deref(), Some("read-input-stream"));
}

// protocol.test.ts line 564
#[tokio::test]
async fn skips_blank_lines_between_agent_messages() {
    let (connection, _requests, peer) = open(AcpConnectionOptions::default());
    peer.send_bytes(format!("\n\r\n \t\n{}\n\n", plan_update()));
    let received = within(connection.raw_notifications().next()).await.unwrap();
    assert!(matches!(
        *received,
        AcpIncomingNotification::SessionUpdate { .. }
    ));
}

// protocol.test.ts line 589
#[tokio::test]
async fn logs_decode_failures_without_the_cause_or_the_payload() {
    let secret = "acp-wire-secret-sentinel";
    let (events, protocol_logging) = logging(true, false);
    let (options, mut terminations) = observed_termination(AcpConnectionOptions {
        protocol_logging,
        ..AcpConnectionOptions::default()
    });
    let (_connection, _requests, peer) = open(options);
    peer.send_bytes(format!("{{\"secret\":\"{secret}\"\n"));
    let error = within(terminations.recv()).await.unwrap();
    assert_eq!(error.tag(), "AcpProtocolParseError");
    assert!(!format!("{error:?}").contains(secret));
    let events = events.lock().unwrap();
    let failed = events
        .iter()
        .find(|event| event.stage == "decode_failed")
        .unwrap();
    assert_eq!(
        *failed,
        AcpProtocolLogEvent {
            direction: "incoming",
            stage: "decode_failed",
            payload: json!({ "operation": "decode-wire-message" }),
        }
    );
}

// protocol.test.ts line 662
#[tokio::test]
async fn does_not_match_a_string_id_with_a_numeric_extension_request() {
    let (connection, _requests, mut peer) = open(AcpConnectionOptions::default());
    let mut reply = Box::pin(
        connection
            .start_ext_request("x/test", json!({ "hello": "world" }))
            .await
            .unwrap()
            .wait(),
    );
    assert_eq!(peer.recv().await["id"], 1);
    peer.send(&json!({ "jsonrpc": "2.0", "id": "1", "result": { "ok": false } }));
    peer.send(&plan_update());
    within(connection.raw_notifications().next()).await.unwrap();
    assert!(reply.as_mut().now_or_never().is_none());

    peer.send(&json!({ "jsonrpc": "2.0", "id": 1, "result": { "ok": true } }));
    assert_eq!(within(reply).await, Ok(json!({ "ok": true })));
}

// protocol.test.ts line 699
#[tokio::test]
async fn correlates_extension_errors_with_their_request() {
    let (connection, _requests, mut peer) = open(AcpConnectionOptions::default());
    let plain =
        json!({ "code": -32602, "message": "Invalid params", "data": { "field": "hello" } });
    let cause = json!({
        "_tag": "Cause",
        "code": -32602,
        "message": "Invalid params",
        "data": [{ "_tag": "Fail", "error": plain }],
    });
    for (id, error) in [(1, cause), (2, plain.clone())] {
        let reply = connection
            .start_ext_request("x/private", json!({ "hello": "world" }))
            .await
            .unwrap();
        peer.recv().await;
        peer.send(&json!({ "jsonrpc": "2.0", "id": id, "error": error }));
        let error = within(reply.wait()).await.unwrap_err();
        assert_eq!(error.tag(), "AcpRequestError");
        assert_eq!(error.code, -32602);
        assert_eq!(error.error_message, "Invalid params");
        assert_eq!(error.data, Some(json!({ "field": "hello" })));
        assert_eq!(error.method.as_deref(), Some("x/private"));
        assert_eq!(error.details.request_id, Some(AcpRpcId::Number(id.into())));
        assert_eq!(error.operation.as_deref(), Some("receive-response"));
    }
}

#[tokio::test]
async fn survives_5000_notifications_before_anyone_reads() {
    let (stdout, mut agent) = tokio::io::duplex(64 * 1024);
    let (stdin, _agent_input) = tokio::io::duplex(1024);
    let (connection, mut events) = AcpConnection::connect(stdout, stdin);
    within(async {
        for index in 0..5000 {
            let frame = json!({ "jsonrpc": "2.0", "method": "x/replay", "params": index });
            agent
                .write_all(format!("{frame}\n").as_bytes())
                .await
                .unwrap();
        }
    })
    .await;
    for index in 0..5000 {
        let expected = AcpIncoming::Notification {
            method: "x/replay".to_owned(),
            params: json!(index),
        };
        assert_eq!(within(events.recv()).await, Some(expected));
    }
    assert!(connection.is_active());
}

#[tokio::test]
async fn accepts_every_envelope_node_accepts() {
    let (connection, _requests, peer) = open(AcpConnectionOptions::default());
    let notifications = connection.raw_notifications();
    peer.send(&json!({ "jsonrpc": "2.0", "id": 99, "result": {} }));
    peer.send(&json!({ "jsonrpc": "2.0", "id": null, "error": { "code": 1, "message": "x" } }));
    peer.send(&json!(5));
    peer.send(&json!({ "method": "x/bare", "extra": true }));
    peer.send(&json!([{ "method": "x/one", "params": 1 }, 7, { "method": "x/two", "params": 2 }]));
    peer.send_bytes(&b"{\"method\":\"x/bytes\",\"params\":\"a\xFFb\"}\r\n"[..]);
    peer.send_bytes(r#"{"method":"x/half","params":["\\ud83d","\ud83d!","\ud83d\ude00"]}"#);
    peer.send_bytes("\n");
    for (method, params) in [
        ("x/bare", json!(null)),
        ("x/one", json!(1)),
        ("x/two", json!(2)),
        ("x/bytes", json!("a\u{fffd}b")),
        ("x/half", json!(["\\ud83d", "\u{fffd}!", "\u{1f600}"])),
    ] {
        let received = within(notifications.next()).await.unwrap();
        assert_eq!((received.method(), received.params()), (method, &params));
    }
    assert!(connection.is_active());
}

#[test]
fn a_long_line_in_small_chunks_is_one_message() {
    let mut decoder = LineDecoder::default();
    let frame = large_notification(1, 4 * MIB);
    let line = format!("\u{feff}{frame}\n");
    let mut lines = Vec::new();
    for chunk in line.as_bytes().chunks(512) {
        lines.extend(decoder.push(chunk, false).unwrap());
    }
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].messages.len(), 1);
    assert_eq!(lines[0].length, frame.to_string().len());
    assert!(decoder.end().is_none());
}
