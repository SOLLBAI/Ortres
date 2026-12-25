//! `apps/server/src/inference/InferenceAdmission.test.ts`: every case, and the capacity `layer`
//! reads.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::Duration;

use futures::future::ready;
use futures::stream::{BoxStream, StreamExt as _};
use pretty_assertions::assert_eq;
use tokio::task::JoinHandle;

use super::super::inference_server_registry::test_support::{TestClock, settle};
use super::*;

const SERVER: &str = "rtx";

type Order = Arc<Mutex<Vec<String>>>;

struct Setup {
    admission: Arc<dyn InferenceAdmission>,
    clock: TestClock,
    order: Order,
    published: Arc<Mutex<Vec<Value>>>,
}

/// A request that holds its permit until `done` is sent.
struct Request {
    done: oneshot::Sender<()>,
    fiber: JoinHandle<Result<(), InferenceAdmissionError>>,
}

fn setup(capacity: usize) -> Setup {
    let clock = TestClock::new();
    let published = Arc::new(Mutex::new(Vec::new()));
    let all = published.clone();
    let admission = make_with_options(InferenceAdmissionOptions {
        capacity: Arc::new(move |_| ready(capacity).boxed()),
        publish: Arc::new(move |_, queue| {
            lock(&all).push(queue);
            ready(()).boxed()
        }),
        now_millis: clock.now_millis(),
        sleep: clock.sleep(),
    });
    Setup {
        admission,
        clock,
        order: Order::default(),
        published,
    }
}

fn ticket(purpose: InferenceRequestPurpose, thread_id: Option<String>) -> AdmissionTicket {
    AdmissionTicket {
        server_id: SERVER.to_owned(),
        purpose,
        thread_id,
    }
}

impl Setup {
    async fn request(&self, name: &str, purpose: InferenceRequestPurpose) -> Request {
        let (done, finished) = oneshot::channel();
        let admitted = self
            .admission
            .admit(ticket(purpose, Some(format!("thread-{name}"))));
        let (order, name) = (self.order.clone(), name.to_owned());
        let fiber = tokio::spawn(async move {
            let _scope = admitted.await?;
            lock(&order).push(name);
            let _ = finished.await;
            Ok(())
        });
        settle().await;
        Request { done, fiber }
    }

    fn last_queue(&self) -> Value {
        lock(&self.published).last().cloned().unwrap()
    }

    fn order(&self) -> Vec<String> {
        lock(&self.order).clone()
    }
}

use InferenceRequestPurpose::{Background, Interactive, Scheduled};

// InferenceAdmission.test.ts:48
#[tokio::test]
async fn serves_interactive_before_scheduled_before_background_fifo_within_a_class() {
    let setup = setup(1);
    let holder = setup.request("holder", Background).await;
    let background = setup.request("background", Background).await;
    let scheduled = setup.request("scheduled", Scheduled).await;
    let first = setup.request("first", Interactive).await;
    let second = setup.request("second", Interactive).await;
    assert_eq!(
        setup.last_queue(),
        json!({
            "capacity": 1,
            "active": [{ "threadId": "thread-holder", "purpose": "background" }],
            "waiting": [
                { "threadId": "thread-first", "purpose": "interactive", "position": 1 },
                { "threadId": "thread-second", "purpose": "interactive", "position": 2 },
                { "threadId": "thread-scheduled", "purpose": "scheduled", "position": 3 },
                { "threadId": "thread-background", "purpose": "background", "position": 4 },
            ],
        })
    );
    let expected = ["holder", "first", "second", "scheduled", "background"];
    for (admitted, releasing) in [holder, first, second, scheduled, background]
        .into_iter()
        .enumerate()
    {
        assert_eq!(setup.order(), expected[..=admitted]);
        releasing.done.send(()).unwrap();
        releasing.fiber.await.unwrap().unwrap();
        settle().await;
    }
    assert_eq!(setup.order(), expected);
    assert_eq!(
        setup.last_queue(),
        json!({ "capacity": 1, "active": [], "waiting": [] })
    );
}

// InferenceAdmission.test.ts:83
#[tokio::test]
async fn promotes_background_work_that_has_waited_past_the_aging_threshold() {
    let setup = setup(1);
    let holder = setup.request("holder", Interactive).await;
    let background = setup.request("background", Background).await;
    let aging = Duration::from_millis(AGING_MS.unsigned_abs());
    setup.clock.adjust(aging).await;
    let _interactive = setup.request("interactive", Interactive).await;
    holder.done.send(()).unwrap();
    settle().await;
    assert_eq!(setup.order(), ["holder", "background"]);
    background.done.send(()).unwrap();
    settle().await;
    assert_eq!(setup.order(), ["holder", "background", "interactive"]);
}

// InferenceAdmission.test.ts:99
#[tokio::test]
async fn frees_a_queued_slot_on_cancel_and_a_held_permit_when_its_scope_closes() {
    let setup = setup(1);
    let scope = setup.admission.admit(ticket(Interactive, None)).await;
    let scope = scope.ok().unwrap();
    assert_eq!(
        setup.last_queue()["active"],
        json!([{ "purpose": "interactive" }])
    );
    let cancelled = setup.request("cancelled", Interactive).await;
    assert_eq!(setup.last_queue()["waiting"].as_array().unwrap().len(), 1);
    cancelled.fiber.abort();
    assert!(cancelled.fiber.await.unwrap_err().is_cancelled());
    settle().await;
    assert_eq!(setup.last_queue()["waiting"], json!([]));

    let _next = setup.request("next", Background).await;
    assert!(setup.order().is_empty());
    drop(scope);
    settle().await;
    assert_eq!(setup.order(), ["next"]);
}

// InferenceAdmission.test.ts:116
#[tokio::test]
async fn refuses_beyond_the_queue_bound_and_gives_up_after_the_max_wait() {
    let setup = setup(1);
    let _holder = setup.request("holder", Interactive).await;
    let mut waiters = Vec::new();
    for index in 0..MAX_WAITING {
        waiters.push(setup.request(&format!("waiter-{index}"), Background).await);
    }
    let full = setup.admission.admit(ticket(Interactive, None)).await;
    assert_eq!(
        full.err(),
        Some(InferenceAdmissionError {
            reason: InferenceAdmissionErrorReason::QueueFull,
            message: "64 requests are already waiting for this inference server.".to_owned(),
        })
    );

    setup.clock.adjust(Duration::from_millis(MAX_WAIT_MS)).await;
    let timed_out = waiters.remove(0).fiber.await.unwrap().unwrap_err();
    assert_eq!(timed_out.reason, InferenceAdmissionErrorReason::TimedOut);
    assert_eq!(
        timed_out.message,
        "No inference slot freed up within 10 minutes."
    );
    assert_eq!(setup.last_queue()["waiting"], json!([]));
}

struct Registry {
    snapshots: Vec<Value>,
    published: Mutex<Vec<(String, Value)>>,
}

impl InferenceServerRegistry for Registry {
    fn current(&self) -> Vec<Value> {
        self.snapshots.clone()
    }

    fn stream_changes(&self) -> BoxStream<'static, Vec<Value>> {
        futures::stream::empty().boxed()
    }

    fn refresh(&self, _: Option<&str>) -> BoxFuture<'_, Vec<Value>> {
        ready(self.current()).boxed()
    }

    fn publish_gateway_queue(&self, id: &str, queue: Value) -> BoxFuture<'_, ()> {
        lock(&self.published).push((id.to_owned(), queue));
        ready(()).boxed()
    }
}

// Not in the TypeScript tests: the branches of `layer`'s capacity.
#[tokio::test]
async fn takes_the_configured_capacity_then_the_probed_one_then_one() {
    let probed = json!({ "id": SERVER, "maxConcurrentRequests": 4 });
    for (config, snapshots, expected) in [
        (json!({ "maxConcurrency": 2 }), vec![probed.clone()], 2),
        (json!({}), vec![probed], 4),
        (json!({}), vec![], 1),
    ] {
        let registry = Arc::new(Registry {
            snapshots,
            published: Mutex::default(),
        });
        let clock = TestClock::new();
        let settings = json!({ "inferenceServers": { SERVER: config } });
        let admission = layer(
            Arc::new(move || ready(Some(settings.clone())).boxed()),
            registry.clone(),
            clock.now_millis(),
            clock.sleep(),
        );
        let scope = admission.admit(ticket(Interactive, None)).await;
        assert!(scope.is_ok());
        let published = lock(&registry.published).clone();
        assert_eq!(published.len(), 1);
        assert_eq!(published[0].0, SERVER);
        assert_eq!(published[0].1["capacity"], expected);
    }
}
