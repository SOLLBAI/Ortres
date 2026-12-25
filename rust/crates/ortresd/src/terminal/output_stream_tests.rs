#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::atomic::{AtomicU64, Ordering};

use futures::FutureExt;
use ortres_protocol::{FromServer, RequestId, Router, Session};
use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::sync::oneshot;
use tokio::time::advance;

use super::*;
use crate::output_protocol::MAX_QUEUED_OUTPUT;

fn output(data: &str) -> Value {
    json!({ "type": "output", "threadId": "thread-1", "terminalId": "default", "data": data })
}

fn snapshot(history: &str) -> Value {
    json!({
        "type": "snapshot",
        "snapshot": {
            "threadId": "thread-1",
            "terminalId": "default",
            "cwd": "/repo",
            "worktreePath": null,
            "status": "running",
            "pid": 1,
            "history": history,
            "exitCode": null,
            "exitSignal": null,
            "label": "bash",
            "updatedAt": "2026-01-01T00:00:00.000Z",
        },
    })
}

/// Stands in for the terminal host: listeners run in publish order, under its lock.
#[derive(Default)]
struct Publisher {
    listeners: Mutex<Vec<(u64, Listener)>>,
    next: AtomicU64,
}

struct Subscribed(Arc<Publisher>, u64);

impl Drop for Subscribed {
    fn drop(&mut self) {
        let id = self.1;
        (self.0.listeners.lock().unwrap()).retain(|(listener, _)| *listener != id);
    }
}

impl Publisher {
    fn subscribe(self: &Arc<Self>, listener: Listener) -> Subscription {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.listeners.lock().unwrap().push((id, listener));
        Box::new(Subscribed(self.clone(), id))
    }

    fn publish(&self, event: &Value) {
        for (_, listener) in self.listeners.lock().unwrap().iter() {
            listener(event);
        }
    }

    async fn listening(&self) -> usize {
        settle().await;
        self.listeners.lock().unwrap().len()
    }
}

/// Lets every task that can run now do so.
async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

/// A snapshot, then live events, as the host's `attach`.
fn attach(publisher: &Arc<Publisher>, history: &str) -> Subscribe {
    let publisher = publisher.clone();
    let first = snapshot(history);
    Box::new(move |listener| {
        let subscription = publisher.subscribe(listener.clone());
        listener(&first);
        async move { Ok(subscription) }.boxed()
    })
}

async fn pull(events: &mut ChunkStream) -> Vec<Value> {
    events.next().await.unwrap().unwrap()
}

fn event_with(field: &str, text: &str) -> Value {
    if field == "message" {
        return json!({
            "threadId": "thread-1", "terminalId": "default", "type": "error", "message": text,
        });
    }
    json!({
        "threadId": if field == "threadId" { text } else { "thread-1" },
        "terminalId": "default",
        "type": "output",
        "data": if field == "data" { text } else { "x" },
    })
}

async fn frame(session: &mut Session) -> Option<FromServer> {
    settle().await;
    session.next().now_or_never()
}

fn chunk(values: Vec<Value>) -> Option<FromServer> {
    Some(FromServer::Chunk {
        request_id: RequestId::String("1".to_owned()),
        values,
    })
}

// apps/server/src/terminal/OutputProtocol.test.ts:35, for the two terminal streams.
#[tokio::test(start_paused = true)]
async fn limits_the_chunks_a_client_has_not_acknowledged() {
    for (field, size, limit) in [
        ("data", 1, 8),
        ("data", 64 * 1024, 1),
        ("message", 64 * 1024, 1),
        ("threadId", 64 * 1024, 1),
    ] {
        let (events, receiver) = tokio::sync::mpsc::unbounded_channel();
        let receiver = Arc::new(Mutex::new(Some(receiver)));
        let router =
            Router::new().windowed_stream("terminal.attach", OUTPUT_WINDOW, move |_, _| {
                let receiver = receiver.lock().unwrap().take().unwrap();
                stream::unfold(receiver, |mut receiver| async move {
                    let event: Value = receiver.recv().await?;
                    Some((Ok(vec![event]), receiver))
                })
                .boxed()
            });
        let mut session = Session::new(Arc::new(router), Vec::new());
        session.handle_value(&json!({
            "_tag": "Request", "id": "1", "tag": "terminal.attach", "payload": null, "headers": [],
        }));
        for index in 0..limit {
            let value = event_with(field, &index.to_string().repeat(size));
            events.send(value.clone()).unwrap();
            assert_eq!(frame(&mut session).await, chunk(vec![value]));
            assert_eq!(frame(&mut session).await, None);
        }
        let resumed = event_with(field, &"i".repeat(size));
        events.send(resumed.clone()).unwrap();
        assert_eq!(frame(&mut session).await, None);
        session.handle_value(&json!({ "_tag": "Ack", "requestId": "1" }));
        assert_eq!(frame(&mut session).await, chunk(vec![resumed]));
        events.send(event_with(field, "j")).unwrap();
        assert_eq!(frame(&mut session).await, None);
        let replies = session.handle_value(&json!({ "_tag": "Interrupt", "requestId": "1" }));
        assert!(matches!(replies[..], [FromServer::Exit { .. }]));
    }
}

// OutputProtocol.test.ts:171
#[tokio::test(start_paused = true)]
async fn releases_only_the_subscriber_that_stopped_acknowledging_and_resumes_safely() {
    let publisher = Arc::new(Publisher::default());
    let serving = publisher.clone();
    let router =
        Arc::new(
            Router::new().windowed_stream("terminal.attach", OUTPUT_WINDOW, move |_, _| {
                terminal_output_stream(
                    attach(&serving, ""),
                    Some(attach(&serving, "fresh history")),
                    256 * 1024,
                )
            }),
        );
    let mut stalled = Session::new(router.clone(), Vec::new());
    let mut healthy = Session::new(router, Vec::new());
    let request = json!({
        "_tag": "Request", "id": "1", "tag": "terminal.attach", "payload": null, "headers": [],
    });
    let ack = json!({ "_tag": "Ack", "requestId": "1" });
    stalled.handle_value(&request);
    healthy.handle_value(&request);
    assert_eq!(frame(&mut stalled).await, chunk(vec![snapshot("")]));
    assert_eq!(frame(&mut healthy).await, chunk(vec![snapshot("")]));
    healthy.handle_value(&ack);

    // Eight unacknowledged chunks fill only the stalled client's window.
    for index in 0..7 {
        let event = output(&format!("before-stall-{index}"));
        advance(Duration::from_millis(3)).await;
        publisher.publish(&event);
        assert_eq!(frame(&mut stalled).await, chunk(vec![event.clone()]));
        assert_eq!(frame(&mut healthy).await, chunk(vec![event]));
        healthy.handle_value(&ack);
    }
    assert_eq!(publisher.listening().await, 2);
    for index in 0..100 {
        let event = output(&format!("{index}:{}", "界".repeat(1365)));
        advance(Duration::from_millis(3)).await;
        publisher.publish(&event);
        assert_eq!(frame(&mut healthy).await, chunk(vec![event]));
        healthy.handle_value(&ack);
        if index == 31 {
            assert_eq!(publisher.listening().await, 2);
        }
    }
    assert_eq!(frame(&mut stalled).await, None);
    assert_eq!(publisher.listening().await, 1);

    stalled.handle_value(&ack);
    let fresh = chunk(vec![snapshot("fresh history")]);
    assert_eq!(frame(&mut stalled).await, fresh);
    assert_eq!(publisher.listening().await, 2);
    for _ in 0..7 {
        stalled.handle_value(&ack);
    }
    let after = output("unique output after recovery");
    advance(Duration::from_millis(3)).await;
    publisher.publish(&after);
    assert_eq!(frame(&mut healthy).await, chunk(vec![after.clone()]));
    assert_eq!(frame(&mut stalled).await, chunk(vec![after]));
    assert_eq!(frame(&mut stalled).await, None);
}

// OutputProtocol.test.ts:273
#[tokio::test(start_paused = true)]
async fn a_recovery_can_be_given_up_while_its_subscription_is_awaited() {
    struct Interrupted(Option<oneshot::Sender<()>>);
    impl Drop for Interrupted {
        fn drop(&mut self) {
            let _ = self.0.take().unwrap().send(());
        }
    }
    let publisher = Arc::new(Publisher::default());
    let (interrupted, was_interrupted) = oneshot::channel();
    let guard = Mutex::new(Some(Interrupted(Some(interrupted))));
    let resync: Subscribe = Box::new(move |_| {
        let guard = guard.lock().unwrap().take();
        async move {
            let _guard = guard;
            futures::future::pending().await
        }
        .boxed()
    });
    let mut events = terminal_output_stream(attach(&publisher, ""), Some(resync), 1024);
    pull(&mut events).await;
    publisher.publish(&output(&"x".repeat(1024)));
    publisher.publish(&output(&"x".repeat(1024)));
    assert_eq!(publisher.listening().await, 0);

    assert_eq!(events.next().now_or_never(), None);
    drop(events);
    was_interrupted.await.unwrap();
    assert_eq!(publisher.listening().await, 0);
}

// OutputProtocol.test.ts:307
#[tokio::test(start_paused = true)]
async fn leaves_no_listener_when_dropped_while_a_subscription_is_handed_over() {
    let publisher = Arc::new(Publisher::default());
    for recovering in [false, true, false, true] {
        let held = || -> Subscribe {
            let publisher = publisher.clone();
            Box::new(move |listener| {
                let subscription = publisher.subscribe(listener.clone());
                listener(&snapshot(""));
                async move {
                    futures::future::pending::<()>().await;
                    Ok(subscription)
                }
                .boxed()
            })
        };
        let first = if recovering {
            attach(&publisher, "")
        } else {
            held()
        };
        let mut events = terminal_output_stream(first, Some(held()), 1024);
        if recovering {
            pull(&mut events).await;
            publisher.publish(&output(&"x".repeat(1024)));
            publisher.publish(&output(&"x".repeat(1024)));
        }
        assert_eq!(events.next().now_or_never(), None);
        assert_eq!(publisher.listening().await, 1);
        drop(events);
        assert_eq!(publisher.listening().await, 0);
    }
}

// OutputProtocol.test.ts:343
#[tokio::test(start_paused = true)]
async fn emits_idle_output_at_once_and_batches_a_burst_until_a_fixed_deadline() {
    let publisher = Arc::new(Publisher::default());
    let mut events = terminal_output_stream(attach(&publisher, ""), None, MAX_QUEUED_OUTPUT);
    assert_eq!(pull(&mut events).await, [snapshot("")]);

    advance(Duration::from_millis(10)).await;
    publisher.publish(&output("a"));
    assert_eq!(pull(&mut events).await, [output("a")]);

    publisher.publish(&output("b"));
    assert_eq!(events.next().now_or_never(), None);
    advance(Duration::from_millis(1)).await;
    assert_eq!(events.next().now_or_never(), None);
    // Arrivals inside the window never push the deadline back.
    publisher.publish(&output("c"));
    publisher.publish(&output("d"));
    let sent_at = Instant::now();
    assert_eq!(
        pull(&mut events).await,
        [output("b"), output("c"), output("d")]
    );
    assert!(sent_at.elapsed() <= Duration::from_millis(2));
}

// OutputProtocol.test.ts:368
#[tokio::test(start_paused = true)]
async fn a_lifecycle_event_flushes_pending_output_early_and_in_order() {
    let publisher = Arc::new(Publisher::default());
    let mut events = terminal_output_stream(attach(&publisher, ""), None, MAX_QUEUED_OUTPUT);
    assert_eq!(pull(&mut events).await, [snapshot("")]);
    publisher.publish(&output("last words"));
    assert_eq!(events.next().now_or_never(), None);
    let closed = json!({ "type": "closed", "threadId": "thread-1", "terminalId": "default" });
    publisher.publish(&closed);
    let flushed = events.next().now_or_never().flatten();
    assert_eq!(flushed, Some(Ok(vec![output("last words"), closed])));
}

// OutputProtocol.test.ts:389
#[tokio::test(start_paused = true)]
async fn full_batches_skip_the_deadline_and_stay_inside_the_window() {
    let publisher = Arc::new(Publisher::default());
    let mut events = terminal_output_stream(attach(&publisher, ""), None, MAX_QUEUED_OUTPUT);
    assert_eq!(pull(&mut events).await, [snapshot("")]);
    // 1,024 code units but 3 KiB of UTF-8.
    let data = "界".repeat(1024);
    for _ in 0..1024 {
        publisher.publish(&output(&data));
    }
    let mut delivered = 0;
    while delivered < 1020 {
        let batch = events.next().now_or_never().flatten().unwrap().unwrap();
        let bytes: usize = (batch.iter())
            .map(|event| event["data"].as_str().unwrap().len())
            .sum();
        assert!(bytes <= 64 * 1024);
        delivered += batch.len();
    }
    assert_eq!(delivered, 1020);
    assert_eq!(events.next().now_or_never(), None);
    assert_eq!(pull(&mut events).await.len(), 4);
}

// OutputProtocol.test.ts:424
#[tokio::test(start_paused = true)]
async fn charges_snapshot_history_but_never_overflows_on_one_snapshot() {
    let publisher = Arc::new(Publisher::default());
    let history = "界".repeat(16 * 1024);
    let mut events = terminal_output_stream(attach(&publisher, &history), None, 32 * 1024);
    // A snapshot larger than the budget is still delivered.
    assert_eq!(pull(&mut events).await, [snapshot(&history)]);
    assert_eq!(publisher.listening().await, 1);
    // Queued snapshots count their history: a second one overflows.
    publisher.publish(&snapshot(&history));
    assert_eq!(publisher.listening().await, 1);
    publisher.publish(&snapshot(&history));
    assert_eq!(publisher.listening().await, 0);
    assert_eq!(events.next().await, None);
}

fn about(terminal_id: &str, kind: &str, data: &str) -> Value {
    json!({ "type": kind, "threadId": "thread-1", "terminalId": terminal_id, "data": data })
}

#[tokio::test]
async fn an_event_reader_that_falls_behind_misses_the_oldest_output_only() {
    let queue = EventQueue::new(64 * 1024);
    queue.put(&Value::Null);
    queue.put(&about("other", "exited", ""));
    for index in 0..10_000 {
        queue.put(&about("default", "activity", ""));
        queue.put(&about(
            "default",
            "output",
            &format!("{index}:{}", "x".repeat(100)),
        ));
        assert!(queue.pending().1 <= 64 * 1024);
    }
    queue.put(&about("default", "output", "sentinel"));
    queue.put(&about("default", "exited", ""));
    let mut events = Vec::new();
    while !queue.pending().0.is_empty() {
        events.extend(queue.next().await);
    }
    assert_eq!(queue.pending().1, 0);
    assert_eq!(&events[..2], [Value::Null, about("other", "exited", "")]);
    let last = events.len() - 2;
    assert_eq!(
        &events[last..],
        [
            about("default", "output", "sentinel"),
            about("default", "exited", "")
        ]
    );
    // What is left of the output has no holes.
    let numbers: Vec<usize> = (events.iter())
        .filter_map(|event| event["data"].as_str()?.split_once(':')?.0.parse().ok())
        .collect();
    assert_eq!(numbers.last(), Some(&9_999));
    assert!(numbers.windows(2).all(|pair| pair[0] + 1 == pair[1]));
    assert!(numbers[0] > 0);
}

#[tokio::test]
async fn an_event_reader_that_keeps_up_misses_nothing() {
    let queue = EventQueue::new(1024);
    for index in 0..100 {
        let event = about("default", "output", &index.to_string());
        queue.put(&event);
        assert_eq!(queue.next().await, [event]);
    }
    // One event larger than the limit still arrives.
    let large = about("default", "output", &"x".repeat(4096));
    queue.put(&large);
    assert_eq!(queue.next().await, [large]);
    assert_eq!(queue.next().now_or_never(), None);
}
