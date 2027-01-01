use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use futures::future::BoxFuture;
use futures::stream;
use ortres_provider::provider_core::server_provider_continuation_requests::layer;
use pretty_assertions::assert_eq;

use super::*;
use crate::provider_session_manager::test_fixture::clock::{Latch, Queue, TestClock, settle};

const THREAD: &str = "thread-provider-continuation";
const PARENT_RUN: &str = "run-provider-continuation-parent";
const DELEGATED_MESSAGE: &str = "message-provider-continuation-delegated";
const TASKS: [&str; 2] = [
    "node-provider-continuation-first",
    "node-provider-continuation-second",
];
const MINUTE_MS: i64 = 60_000;

type Reads = Box<dyn Fn() -> BoxFuture<'static, ThreadRecords> + Send + Sync>;
type Dispatches = Box<dyn Fn(Value) -> BoxFuture<'static, Dispatched> + Send + Sync>;
type Dispatched = Result<OrchestratorV2DispatchResult, ThreadManagementFailure>;

struct Threads {
    records: Reads,
    dispatch: Dispatches,
    updates: Vec<Value>,
}

impl ThreadRecordReads for Threads {
    fn get_thread_records<'a>(
        &'a self,
        _thread_id: &'a str,
        _fields: &'a [ProjectionRecordField],
        _filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>> {
        Box::pin(async { Ok((self.records)().await) })
    }
}

impl ThreadDispatch for Threads {
    fn dispatch<'a>(&'a self, command: &'a Value) -> BoxFuture<'a, Dispatched> {
        (self.dispatch)(command.clone())
    }
}

impl ContinuationThreads for Threads {
    fn stream_stored_events_from(
        &self,
        input: StreamInput,
    ) -> BoxStream<'static, Result<StreamEvent, OrchestratorError>> {
        assert_eq!(input.thread_id.as_deref(), Some(THREAD));
        assert_eq!(input.after_sequence, Some(7.0));
        assert_eq!(input.event_type.as_deref(), Some("run.updated"));
        stream::iter(self.updates.clone())
            .map(|event| Ok(Arc::new(event)))
            .boxed()
    }
}

struct World {
    requests: ProviderContinuationRequests,
    clock: Arc<TestClock>,
    _worker: ProviderContinuationService,
}

fn world(threads: Threads) -> World {
    let requests = layer();
    let clock = Arc::new(TestClock::default());
    let worker =
        ProviderContinuationService::new(requests.clone(), Arc::new(threads), clock.clone());
    World {
        requests,
        clock,
        _worker: worker,
    }
}

fn dispatched() -> OrchestratorV2DispatchResult {
    OrchestratorV2DispatchResult {
        sequence: 7,
        stored_events: Vec::new(),
        replayed: false,
    }
}

/// `layerTest`: accepts every command.
fn accepting(records: ThreadRecords, accepted: &Queue<Value>) -> Threads {
    let accepted = accepted.clone();
    Threads {
        records: always(records),
        dispatch: Box::new(move |command| {
            accepted.offer(command);
            Box::pin(async { Ok(dispatched()) })
        }),
        updates: Vec::new(),
    }
}

fn always(records: ThreadRecords) -> Reads {
    Box::new(move || {
        let records = records.clone();
        Box::pin(async move { records })
    })
}

fn records() -> ThreadRecords {
    ThreadRecords {
        thread: json!({ "archivedAt": null, "deletedAt": null }),
        ..ThreadRecords::default()
    }
}

fn delegated_records(disposition: &str) -> ThreadRecords {
    ThreadRecords {
        runs: vec![json!({
            "id": PARENT_RUN,
            "delegatedCompletion": {
                "disposition": disposition,
                "nextGeneration": 2,
                "delivery": { "generation": 1, "messageId": DELEGATED_MESSAGE, "taskIds": TASKS },
            },
        })],
        ..records()
    }
}

fn request(detail: Option<&str>) -> ProviderContinuationRequest {
    let detail = detail.map(str::to_owned);
    let driver = "continuation-test";
    ProviderContinuationRequest::new(THREAD, "provider-thread-continuation", driver, detail)
}

fn delegated_request() -> ProviderContinuationRequest {
    ProviderContinuationRequest {
        delivery: Some(ContinuationDelivery::MessageText),
        delegated_completion: Some(DelegatedCompletion {
            parent_run_id: PARENT_RUN.to_owned(),
            generation: 1,
            message_id: DELEGATED_MESSAGE.to_owned(),
        }),
        ..request(None)
    }
}

fn disabled() -> ThreadManagementFailure {
    ThreadManagementFailure::Management(ThreadManagementError::ProviderInstanceDisabled {
        project_id: "project-provider-continuation-disabled".to_owned(),
        instance_id: "instance-provider-continuation-disabled".to_owned(),
    })
}

fn refusing(records: ThreadRecords, refusal: fn() -> ThreadManagementFailure) -> Threads {
    Threads {
        records: always(records),
        dispatch: Box::new(move |_| Box::pin(async move { Err(refusal()) })),
        updates: Vec::new(),
    }
}

fn sets(flag: &Arc<AtomicBool>, value: bool) -> Arc<dyn Fn() -> EffectFuture<()> + Send + Sync> {
    let flag = Arc::clone(flag);
    Arc::new(move || {
        flag.store(value, Ordering::SeqCst);
        Box::pin(async {})
    })
}

/// `makeGuard`: a request is current until the next capture.
#[derive(Clone, Default)]
struct Guard {
    generation: Arc<tokio::sync::Mutex<usize>>,
    completed: Latch,
}

impl Guard {
    async fn capture(
        &self,
    ) -> Arc<dyn Fn(EffectFuture<DispatchExit>) -> EffectFuture<Option<DispatchExit>> + Send + Sync>
    {
        let captured = {
            let mut generation = self.generation.lock().await;
            *generation += 1;
            *generation
        };
        let guard = self.clone();
        Arc::new(move |effect| {
            let guard = guard.clone();
            Box::pin(async move {
                let generation = guard.generation.lock().await;
                let exit = if *generation == captured {
                    Some(effect.await)
                } else {
                    None
                };
                guard.completed.open();
                exit
            })
        })
    }

    async fn invalidate(&self) {
        *self.generation.lock().await += 1;
    }
}

#[tokio::test]
async fn recovers_an_unaccepted_persisted_steer_using_the_same_delivery_identity() {
    let mut recovered = delegated_records("open");
    recovered.runs.push(json!({
        "id": "interrupted-mailbox-run",
        "status": "interrupted",
        "userMessageId": "original-user-input",
    }));
    recovered.messages = vec![json!({
        "id": DELEGATED_MESSAGE,
        "runId": "interrupted-mailbox-run",
        "delegatedCompletion": { "parentRunId": PARENT_RUN, "generation": 1, "taskIds": [] },
    })];
    let accepted = Queue::default();
    let world = world(accepting(recovered, &accepted));
    world.requests.offer(delegated_request());
    let command = accepted.take().await;
    assert_eq!(command["messageId"], DELEGATED_MESSAGE);
    assert_eq!(command["delegatedCompletion"]["generation"], 1);
    assert_eq!(command["delegatedCompletion"]["taskIds"], json!(TASKS));
}

#[tokio::test]
async fn delivers_a_message_text_wake_as_a_real_prompt_not_a_buffered_wake() {
    let accepted = Queue::default();
    let world = world(accepting(records(), &accepted));
    let notification = json!({
        "source": { "kind": "monitor" },
        "outcome": "updated",
        "summary": "Monitor updated",
    });
    world.requests.offer(ProviderContinuationRequest {
        notification: Some(notification.clone()),
        delivery: Some(ContinuationDelivery::MessageText),
        ..request(Some("Delegated task completed."))
    });
    let command = accepted.take().await;
    assert_eq!(command["creationSource"], "server");
    assert_eq!(command["text"], "Delegated task completed.");
    assert_eq!(command["notification"], notification);
}

#[tokio::test]
async fn dispatches_a_current_delegated_completion_as_one_server_owned_queued_message() {
    let accepted = Queue::default();
    let world = world(accepting(delegated_records("open"), &accepted));
    world.requests.offer(delegated_request());
    let mut command = accepted.take().await;
    let command_id = command["commandId"].take();
    assert!(command_id.as_str().unwrap().starts_with("command:"));
    assert_eq!(
        command,
        json!({
            "type": "message.dispatch",
            "commandId": null,
            "threadId": THREAD,
            "messageId": DELEGATED_MESSAGE,
            "text": "Delegated tasks node-provider-continuation-first, node-provider-continuation-second reached terminal states. Use task_status with each taskId to read the results.",
            "attachments": [],
            "dispatchMode": { "type": "queue_after_active" },
            "createdBy": "agent",
            "creationSource": "server",
            "delegatedCompletion": {
                "parentRunId": PARENT_RUN,
                "generation": 1,
                "taskIds": TASKS,
            },
        })
    );
}

#[tokio::test]
async fn a_project_disabled_instance_refuses_a_delegated_completion_wake_once_and_disposes_it() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let disposed = Queue::default();
    let cleared = Arc::new(AtomicBool::new(false));
    let (tried, dispositions) = (Arc::clone(&attempts), disposed.clone());
    let world = world(Threads {
        records: always(delegated_records("open")),
        dispatch: Box::new(move |command| {
            if command["type"] == "message.dispatch" {
                tried.fetch_add(1, Ordering::SeqCst);
                return Box::pin(async { Err(disabled()) });
            }
            dispositions.offer(command);
            Box::pin(async { Ok(dispatched()) })
        }),
        updates: Vec::new(),
    });
    world.requests.offer(ProviderContinuationRequest {
        clear_if_current: Some(sets(&cleared, true)),
        ..delegated_request()
    });
    settle().await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(cleared.load(Ordering::SeqCst));
    let dispositions: Vec<Value> = disposed.take_all();
    let of = |key: &str| -> Vec<Value> {
        let commands = dispositions.iter();
        commands.map(|command| command[key].clone()).collect()
    };
    assert_eq!(of("taskId"), TASKS);
    assert_eq!(
        of("type"),
        ["delegated_task.completion-delivery.dispose"; 2]
    );
    assert_eq!(of("parentThreadId"), [THREAD; 2]);

    world.clock.adjust(60 * MINUTE_MS).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(disposed.poll().is_none());
}

#[tokio::test]
async fn an_adapter_sees_the_refusal_that_clears_its_sticky_continuation_flag() {
    let requested = Arc::new(AtomicBool::new(true));
    let world = world(refusing(records(), disabled));
    let flag = Arc::clone(&requested);
    world.requests.offer(ProviderContinuationRequest {
        dispatch_if_current: Some(Arc::new(move |effect| {
            let flag = Arc::clone(&flag);
            Box::pin(async move {
                let exit = effect.await;
                if exit.is_err() {
                    flag.store(false, Ordering::SeqCst);
                }
                Some(exit)
            })
        })),
        ..request(None)
    });
    settle().await;
    assert!(!requested.load(Ordering::SeqCst));
}

#[tokio::test]
async fn clears_a_sticky_offer_for_an_adapter_that_does_not_clear_itself_on_failure() {
    let wake_held = Arc::new(AtomicBool::new(true));
    let world = world(refusing(records(), disabled));
    world.requests.offer(ProviderContinuationRequest {
        dispatch_if_current: Some(Arc::new(|effect| {
            Box::pin(async move { Some(effect.await) })
        })),
        clear_if_current: Some(sets(&wake_held, false)),
        ..request(None)
    });
    settle().await;
    assert!(!wake_held.load(Ordering::SeqCst));
}

fn disk_full() -> ThreadManagementFailure {
    ThreadManagementFailure::Defect(Arc::new(std::io::Error::other(
        "SQLITE_FULL: database or disk is full",
    )))
}

#[tokio::test]
async fn clears_a_sticky_offer_when_a_non_delegated_wake_dispatch_fails_generically() {
    let wake_held = Arc::new(AtomicBool::new(true));
    let world = world(refusing(records(), disk_full));
    world.requests.offer(ProviderContinuationRequest {
        clear_if_current: Some(sets(&wake_held, false)),
        ..request(None)
    });
    settle().await;
    assert!(!wake_held.load(Ordering::SeqCst));
}

#[tokio::test]
async fn retries_a_failed_delegated_completion_after_a_growing_delay() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let tried = Arc::clone(&attempts);
    let world = world(Threads {
        records: always(delegated_records("open")),
        dispatch: Box::new(move |_| {
            let attempt = tried.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if attempt < 2 {
                    Err(disk_full())
                } else {
                    Ok(dispatched())
                }
            })
        }),
        updates: Vec::new(),
    });
    world.requests.offer(delegated_request());
    for (passed_ms, expected) in [(99, 1), (1, 2), (199, 2), (1, 3), (60_000, 3)] {
        world.clock.adjust(passed_ms).await;
        assert_eq!(attempts.load(Ordering::SeqCst), expected);
    }
}

#[tokio::test]
async fn delays_a_delegated_completion_retry_and_ignores_duplicates_while_waiting() {
    let accepted = Queue::default();
    let world = world(accepting(delegated_records("open"), &accepted));
    let mut delayed = delegated_request();
    delayed.delay_ms = Some(5_000);
    world.requests.offer(delayed.clone());
    settle().await;
    assert_eq!(accepted.poll(), None);
    world.requests.offer(delayed);
    settle().await;
    world.clock.adjust(4_999).await;
    assert_eq!(accepted.poll(), None);
    world.clock.adjust(1).await;
    let command = accepted.take().await;
    assert_eq!(command["type"], "message.dispatch");
    assert_eq!(command["messageId"], DELEGATED_MESSAGE);
    assert_eq!(accepted.poll(), None);
}

#[tokio::test]
async fn drops_stopped_and_disposed_delegated_completions_instead_of_reviving_them() {
    for disposition in ["stopped", "disposed"] {
        let accepted = Queue::default();
        let world = world(accepting(delegated_records(disposition), &accepted));
        world.requests.offer(delegated_request());
        settle().await;
        assert_eq!(accepted.poll(), None);
    }
}

#[tokio::test]
async fn does_not_redispatch_a_persisted_delegated_completion_message_during_recovery() {
    let mut persisted = delegated_records("open");
    persisted.messages = vec![json!({ "id": DELEGATED_MESSAGE })];
    let accepted = Queue::default();
    let world = world(accepting(persisted, &accepted));
    world.requests.offer(delegated_request());
    settle().await;
    assert_eq!(accepted.poll(), None);
}

#[tokio::test]
async fn dispatches_a_current_request_exactly_once() {
    let accepted = Queue::default();
    let world = world(accepting(records(), &accepted));
    world.requests.offer(request(None));
    let command = accepted.take().await;
    let message_id = command["messageId"].as_str().unwrap();
    assert_eq!(
        command,
        json!({
            "type": "message.dispatch",
            "commandId": format!("provider-continuation:{message_id}"),
            "threadId": THREAD,
            "messageId": message_id,
            "text": "Background task completed.",
            "notification": {
                "source": { "kind": "background_task" },
                "outcome": "updated",
                "summary": "Background activity updated",
            },
            "attachments": [],
            "dispatchMode": { "type": "queue_after_active" },
            "createdBy": "agent",
            "creationSource": "provider",
        })
    );
    settle().await;
    assert_eq!(accepted.poll(), None);
}

/// Stops the first read until `release` opens.
fn reads_held_once(entered: &Latch, release: &Latch) -> Reads {
    let (entered, release) = (entered.clone(), release.clone());
    let is_first = AtomicBool::new(true);
    Box::new(move || {
        let is_held = is_first.swap(false, Ordering::SeqCst);
        let (entered, release) = (entered.clone(), release.clone());
        Box::pin(async move {
            if is_held {
                entered.open();
                release.wait().await;
            }
            records()
        })
    })
}

#[tokio::test]
async fn drops_a_request_invalidated_while_projection_is_blocked() {
    let (entered, release) = (Latch::default(), Latch::default());
    let accepted = Queue::default();
    let world = world(Threads {
        records: reads_held_once(&entered, &release),
        ..accepting(records(), &accepted)
    });
    let guard = Guard::default();
    world.requests.offer(ProviderContinuationRequest {
        dispatch_if_current: Some(guard.capture().await),
        ..request(None)
    });
    entered.wait().await;
    guard.invalidate().await;
    release.open();
    guard.completed.wait().await;
    assert_eq!(accepted.poll(), None);
}

#[tokio::test]
async fn does_not_revive_an_old_request_when_a_later_generation_is_current() {
    let (entered, release) = (Latch::default(), Latch::default());
    let accepted = Queue::default();
    let world = world(Threads {
        records: reads_held_once(&entered, &release),
        ..accepting(records(), &accepted)
    });
    let guard = Guard::default();
    world.requests.offer(ProviderContinuationRequest {
        dispatch_if_current: Some(guard.capture().await),
        ..request(Some("A"))
    });
    entered.wait().await;
    world.requests.offer(ProviderContinuationRequest {
        dispatch_if_current: Some(guard.capture().await),
        ..request(Some("B"))
    });
    release.open();
    assert_eq!(accepted.take().await["text"], "B");
    settle().await;
    assert_eq!(accepted.poll(), None);
}

#[tokio::test]
async fn a_wake_held_by_another_threads_parent_lock_does_not_delay_other_threads_wakes() {
    const BLOCKED: &str = "thread-provider-continuation-blocked-child";
    let clock = Arc::new(TestClock::default());
    let requests = layer();
    let accepted = Queue::default();
    let (dispatch_clock, dispatched_at) = (Arc::clone(&clock), accepted.clone());
    let threads = Threads {
        records: always(records()),
        dispatch: Box::new(move |command| {
            let (clock, dispatched_at) = (Arc::clone(&dispatch_clock), dispatched_at.clone());
            Box::pin(async move {
                if command["threadId"] == BLOCKED {
                    clock.sleep(Duration::from_secs(10 * 60)).await;
                }
                let thread_id = command["threadId"].as_str().unwrap().to_owned();
                dispatched_at.offer((thread_id, clock.now()));
                Ok(dispatched())
            })
        }),
        updates: Vec::new(),
    };
    let _worker =
        ProviderContinuationService::new(requests.clone(), Arc::new(threads), clock.clone());
    requests.offer(ProviderContinuationRequest {
        thread_id: BLOCKED.to_owned(),
        ..request(None)
    });
    requests.offer(request(None));
    clock.adjust(10 * MINUTE_MS).await;
    assert_eq!(
        accepted.take_all(),
        [(THREAD.to_owned(), 0), (BLOCKED.to_owned(), 10 * MINUTE_MS)]
    );
}

#[tokio::test]
async fn releases_the_wake_only_when_its_run_ends_without_starting() {
    for (started_at, is_released) in [(Value::Null, true), (json!("2026-01-01"), false)] {
        let update = |id: &str, status: &str| {
            let run = json!({ "id": id, "status": status, "startedAt": started_at });
            json!({ "sequence": 8, "event": { "type": "run.updated", "payload": run } })
        };
        let released = Arc::new(AtomicBool::new(false));
        let world = world(Threads {
            records: always(records()),
            dispatch: Box::new(|command| {
                let created = |id: &str, message_id: &Value| {
                    let run = json!({ "id": id, "userMessageId": message_id });
                    json!({ "sequence": 7, "event": { "type": "run.created", "payload": run } })
                };
                let stored_events = vec![
                    created("other", &json!("other")),
                    created("wake", &command["messageId"]),
                ];
                Box::pin(async {
                    Ok(OrchestratorV2DispatchResult {
                        stored_events,
                        ..dispatched()
                    })
                })
            }),
            updates: vec![
                update("other", "cancelled"),
                update("wake", "queued"),
                update("wake", "cancelled"),
            ],
        });
        world.requests.offer(ProviderContinuationRequest {
            on_run_ended_without_starting: Some(sets(&released, true)),
            ..request(None)
        });
        settle().await;
        assert_eq!(released.load(Ordering::SeqCst), is_released);
    }
}
