//! Replays transcripts recorded from effect's RpcServer
//! (`node scripts/rust-protocol-fixtures.ts`) against the Rust server.

use futures::channel::mpsc;
use futures::{FutureExt, SinkExt, StreamExt, stream};
use ortres_protocol::frame::{FrameJoiner, split_frame};
use ortres_protocol::message::error_defect;
use ortres_protocol::{Client, ClientOptions, Failure, Router, ServerOptions, serve_connection};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

const SERVER_FIXTURES: &str = include_str!("fixtures/server.json");
const FRAME_FIXTURES: &str = include_str!("fixtures/frame-parts.json");

/// The handlers of the TS fixture server, ported.
fn test_router() -> Router {
    Router::new()
        .unary("test.echo", |payload, _| {
            async move {
                match payload.get("text") {
                    Some(Value::String(text)) => Ok(json!({ "text": text })),
                    Some(_) => Err(Failure::Die(json!("Expected string\n  at [\"text\"]"))),
                    None => Err(Failure::Die(json!("Missing key\n  at [\"text\"]"))),
                }
            }
            .boxed()
        })
        .unary("test.void", |payload, _| {
            async move { expect_null(&payload).map(|()| Value::Null) }.boxed()
        })
        .unary("test.fail", |_, _| {
            async {
                Err(Failure::Fail(
                    json!({ "_tag": "TestError", "reason": "nope" }),
                ))
            }
            .boxed()
        })
        .unary("test.die", |_, _| {
            async { Err(Failure::Die(error_defect("Error", "boom"))) }.boxed()
        })
        .unary("test.slow", |payload, _| {
            async move {
                expect_null(&payload)?;
                std::future::pending::<()>().await;
                Ok(Value::Null)
            }
            .boxed()
        })
        .stream("test.count", |payload, _| {
            let n = payload.get("n").and_then(Value::as_u64).unwrap_or(0);
            stream::iter([Ok((1..=n).map(Value::from).collect())]).boxed()
        })
        .stream("test.countFail", |_, _| {
            stream::iter([
                Ok(vec![json!(1), json!(2)]),
                Err(Failure::Fail(
                    json!({ "_tag": "TestError", "reason": "stopped" }),
                )),
            ])
            .boxed()
        })
}

fn expect_null(payload: &Value) -> Result<(), Failure> {
    if payload.is_null() {
        Ok(())
    } else {
        Err(Failure::Die(json!("Expected null")))
    }
}

/// Fiber ids and V8's JSON.parse wording cannot match; everything else must.
fn normalize(frame: &str) -> Value {
    let mut value: Value = serde_json::from_str(frame).unwrap_or(Value::Null);
    if let Some(cause) = value
        .pointer_mut("/exit/cause")
        .and_then(Value::as_array_mut)
    {
        for reason in cause {
            if reason.get("_tag") == Some(&json!("Interrupt")) {
                reason["fiberId"] = json!("<fiber>");
            }
        }
    }
    if value.pointer("/defect/name") == Some(&json!("SyntaxError")) {
        value["defect"]["message"] = json!("<syntax error>");
    }
    value
}

async fn settle(received: &mut mpsc::UnboundedReceiver<String>) -> Vec<String> {
    let mut frames = Vec::new();
    while let Ok(Some(frame)) =
        tokio::time::timeout(Duration::from_millis(50), received.next()).await
    {
        frames.push(frame);
    }
    frames
}

#[tokio::test]
async fn server_matches_effect_rpc_server() {
    let fixtures: serde_json::Map<String, Value> =
        serde_json::from_str(SERVER_FIXTURES).unwrap_or_default();
    assert!(fixtures.len() >= 19);
    let router = Arc::new(test_router());
    for (name, steps) in fixtures {
        let (mut to_server, from_client) = mpsc::unbounded::<String>();
        let (to_client, mut from_server) = mpsc::unbounded::<String>();
        let server = tokio::spawn(serve_connection(
            from_client,
            to_client.sink_map_err(|_| ()),
            router.clone(),
            ServerOptions::default(),
        ));
        for step in steps.as_array().cloned().unwrap_or_default() {
            for frame in step["send"].as_array().cloned().unwrap_or_default() {
                let frame = frame.as_str().unwrap_or_default().to_string();
                to_server.send(frame).await.unwrap_or_default();
            }
            let expected: Vec<Value> = step["receive"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|frame| normalize(frame.as_str().unwrap_or_default()))
                .collect();
            let actual: Vec<Value> = settle(&mut from_server)
                .await
                .iter()
                .map(|f| normalize(f))
                .collect();
            assert_eq!(
                actual, expected,
                "case {name}, after sending {}",
                step["send"]
            );
        }
        to_server.close_channel();
        let _ = server.await;
    }
}

#[test]
fn split_frame_matches_typescript() {
    let vectors: Vec<Value> = serde_json::from_str(FRAME_FIXTURES).unwrap_or_default();
    assert!(!vectors.is_empty());
    for vector in vectors {
        let frame = vector["frame"].as_str().unwrap_or_default();
        let part_bytes = vector["partBytes"].as_u64().unwrap_or_default() as usize;
        let expected: Vec<String> =
            serde_json::from_value(vector["parts"].clone()).unwrap_or_default();
        let parts = split_frame(frame, part_bytes);
        assert_eq!(parts, expected, "{frame:?} at {part_bytes} bytes");
        let mut joiner = FrameJoiner::default();
        let joined = parts
            .iter()
            .map(|part| joiner.push(part))
            .last()
            .unwrap_or_default();
        assert_eq!(joined, frame);
    }
}

#[tokio::test]
async fn client_talks_to_server() {
    let (to_server, from_client) = mpsc::unbounded::<String>();
    let (to_client, from_server) = mpsc::unbounded::<String>();
    // Split every frame so the client must join parts.
    let tiny_parts = from_server.flat_map(|frame| stream::iter(split_frame(&frame, 8)));
    tokio::spawn(serve_connection(
        from_client,
        to_client.sink_map_err(|_| ()),
        Arc::new(test_router()),
        ServerOptions::default(),
    ));
    let (client, driver) = Client::connect(
        tiny_parts.boxed(),
        to_server.sink_map_err(|_| ()),
        ClientOptions::default(),
    );
    tokio::spawn(driver);

    assert_eq!(
        client
            .call("test.echo", json!({ "text": "xin chào" }))
            .await,
        Ok(json!({ "text": "xin chào" }))
    );
    assert_eq!(
        client.call("test.fail", Value::Null).await,
        Err(ortres_protocol::CallError::Fail(
            json!({ "_tag": "TestError", "reason": "nope" })
        ))
    );
    assert_eq!(
        client.call("no.such.method", Value::Null).await,
        Err(ortres_protocol::CallError::Die(json!(
            "Unknown request tag: no.such.method"
        )))
    );
    let values: Vec<_> = client
        .subscribe("test.count", json!({ "n": 4 }))
        .collect()
        .await;
    assert_eq!(
        values,
        vec![Ok(json!(1)), Ok(json!(2)), Ok(json!(3)), Ok(json!(4))]
    );
    let values: Vec<_> = client
        .subscribe("test.countFail", Value::Null)
        .collect()
        .await;
    assert_eq!(
        values,
        vec![
            Ok(json!(1)),
            Ok(json!(2)),
            Err(ortres_protocol::CallError::Fail(
                json!({ "_tag": "TestError", "reason": "stopped" })
            ))
        ]
    );
}

#[tokio::test]
async fn a_handler_that_panics_ends_only_its_request() {
    fn boom<T>() -> T {
        std::panic::resume_unwind(Box::new("boom"))
    }
    let router = Router::new()
        .unary("test.panic", |_, _| async { boom() }.boxed())
        .stream("test.panicStream", |_, _| {
            stream::once(async { Ok(vec![json!(1)]) })
                .chain(stream::once(async { boom() }))
                .boxed()
        })
        .unary("test.echo", |payload, _| async move { Ok(payload) }.boxed());
    let (mut to_server, from_client) = mpsc::unbounded::<String>();
    let (to_client, mut from_server) = mpsc::unbounded::<String>();
    tokio::spawn(serve_connection(
        from_client,
        to_client.sink_map_err(|_| ()),
        Arc::new(router),
        ServerOptions::default(),
    ));
    for (id, tag) in [
        ("1", "test.panic"),
        ("2", "test.panicStream"),
        ("3", "test.echo"),
    ] {
        let request = json!({
            "_tag": "Request", "id": id, "tag": tag, "payload": "hi", "headers": [],
        });
        let _ = to_server.send(request.to_string()).await;
    }
    let _ = to_server
        .send(json!({ "_tag": "Ack", "requestId": "2" }).to_string())
        .await;
    let mut exits = std::collections::BTreeMap::new();
    while exits.len() < 3 {
        let frame = from_server.next().await.unwrap_or_default();
        let frame: Value = serde_json::from_str(&frame).unwrap_or_default();
        assert!(!frame.is_null(), "the connection closed");
        if frame["_tag"] == "Exit" {
            exits.insert(frame["requestId"].to_string(), frame["exit"].clone());
        }
    }
    let died = json!({
        "_tag": "Failure",
        "cause": [{ "_tag": "Die", "defect": "The request failed unexpectedly on the server." }],
    });
    assert_eq!(
        exits.into_values().collect::<Vec<_>>(),
        [
            died.clone(),
            died,
            json!({ "_tag": "Success", "value": "hi" })
        ]
    );
}

#[tokio::test]
async fn closing_the_connection_cancels_running_requests() {
    struct Flag(Arc<std::sync::atomic::AtomicBool>);
    impl Drop for Flag {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = dropped.clone();
    let router = Router::new().unary("test.hold", move |_, _| {
        let guard = Flag(flag.clone());
        async move {
            let _guard = guard;
            std::future::pending::<()>().await;
            Ok(Value::Null)
        }
        .boxed()
    });
    let (mut to_server, from_client) = mpsc::unbounded::<String>();
    let (to_client, _from_server) = mpsc::unbounded::<String>();
    let server = tokio::spawn(serve_connection(
        from_client,
        to_client.sink_map_err(|_| ()),
        Arc::new(router),
        ServerOptions::default(),
    ));
    let request = r#"{"_tag":"Request","id":"1","tag":"test.hold","payload":null,"headers":[]}"#;
    to_server
        .send(request.to_string())
        .await
        .unwrap_or_default();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!dropped.load(std::sync::atomic::Ordering::SeqCst));
    to_server.close_channel();
    let _ = server.await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(dropped.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test(start_paused = true)]
async fn heartbeat_sends_pong() {
    let (_to_server, from_client) = mpsc::unbounded::<String>();
    let (to_client, mut from_server) = mpsc::unbounded::<String>();
    tokio::spawn(serve_connection(
        from_client,
        to_client.sink_map_err(|_| ()),
        Arc::new(Router::new()),
        ServerOptions {
            heartbeat: Some(Duration::from_secs(20)),
            ..ServerOptions::default()
        },
    ));
    tokio::time::sleep(Duration::from_secs(19)).await;
    assert!(from_server.next().now_or_never().is_none());
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        from_server.next().await.as_deref(),
        Some(r#"{"_tag":"Pong"}"#)
    );
}
