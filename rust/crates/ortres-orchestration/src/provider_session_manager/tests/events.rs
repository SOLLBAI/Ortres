//! The events of a session, and how its subscribers learn of its end.

use futures::StreamExt;
use ortres_provider::adapter_event::{
    OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass,
    OrchestrationV2ProviderRetry,
};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_id_allocator::{allocate, derive};
use ortres_provider::provider_failure::{
    ProviderRetryTurnItemInput, RetryTurnItemStatus, make_provider_retry_turn_item,
};
use ortres_provider::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use pretty_assertions::assert_eq;

use super::super::retry_stalls::{AfterWindow, RetryStalls};
use super::super::test_fixture::*;
use super::detaching::pending_runtime_request;
use super::*;
use crate::event_sink::stream::StreamInput;
use crate::provider_event_ingestor::normalize::with;

const MINUTE: i64 = 60_000;

fn find<'a>(records: &'a Value, id: &str) -> &'a Value {
    let mut records = records.as_array().unwrap().iter();
    records.find(|record| record["id"] == id).unwrap()
}

#[tokio::test]
async fn interrupts_event_subscriptions_on_server_shutdown() {
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-shutdown-subscription";
    let session = world.create_thread(thread_id).await;
    let runtime = world.open(thread_id, &session).await;
    let buffered = runtime.subscribe_events().unwrap().await.unwrap();
    let mut active = runtime.subscribe_events().unwrap().await.unwrap();
    world
        .events_of(&session)
        .offer(world.session_updated(&runtime, "ready"));
    assert!(active.events.next().await.unwrap().is_ok());

    world.manager.shutdown().await;

    let events: Vec<_> = buffered.events.collect().await;
    assert_eq!(events, [Err(ProviderAdapterV2Error::Interrupted)]);
}

#[tokio::test]
async fn drains_subscribers_when_the_provider_stops() {
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-provider-stop";
    let session = world.create_thread(thread_id).await;
    let runtime = world.open(thread_id, &session).await;
    let subscription = runtime.subscribe_events().unwrap().await.unwrap();
    let collected = tokio::spawn(subscription.events.collect::<Vec<_>>());
    let queue = world.events_of(&session);
    let provider_thread_id = derive_provider_thread("provider-stop-thread");
    queue.offer(world.turn_terminal(&provider_thread_id, 1));
    queue.offer(world.session_updated(&runtime, "stopped"));
    queue.end();

    let events = collected.await.unwrap();
    let types: Vec<Value> = (events.iter())
        .map(|event| serde_json::to_value(event.as_ref().unwrap()).unwrap()["type"].clone())
        .collect();
    assert_eq!(types, ["turn.terminal", "provider_session.updated"]);
    assert_eq!(world.provider.unloads.take().await, "close");
    assert!(world.get(&session).await.is_none());
    assert_eq!(world.provider.state().close_count, 1);
}

fn stored_extension_statuses(projection: &Value) -> &Value {
    let sessions = projection["providerSessions"].as_array().unwrap();
    &sessions.last().unwrap()["extensionStatuses"]
}

#[tokio::test]
async fn projects_idle_extension_statuses_and_rejects_a_retired_runtimes_updates() {
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        extension_statuses: Some(json!([{ "key": "initial", "text": "Watching" }])),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-extension-status";
    let session = world.create_thread(thread_id).await;
    let runtime = world.open(thread_id, &session).await;
    let session_with = |session: &Value, statuses: &Value| {
        json!({
            "type": "provider_session.updated",
            "driver": DRIVER,
            "providerSession": with(
                session.clone(),
                [("extensionStatuses", statuses.clone())],
            ),
        })
    };
    let opened = runtime.provider_session().clone();
    let mut first_client = runtime.subscribe_events().unwrap().await.unwrap();
    let mut second_client = runtime.subscribe_events().unwrap().await.unwrap();
    let old_queue = world.events_of(&session);
    let statuses = json!([{ "key": "watch", "text": "Watching 4 files" }]);
    old_queue.offer(session_with(&opened, &statuses));
    assert!(first_client.events.next().await.unwrap().is_ok());
    assert!(second_client.events.next().await.unwrap().is_ok());
    let projection = world.projection(thread_id).await;
    assert_eq!(stored_extension_statuses(&projection), &statuses);

    let reused = world.open(thread_id, &session).await;
    assert_eq!(reused.provider_session()["extensionStatuses"], statuses);
    let updated = world.event(
        "provider-session.updated",
        thread_id,
        reused.provider_session().clone(),
    );
    let of_instance = [
        ("driver", json!(DRIVER)),
        ("providerInstanceId", json!(INSTANCE)),
    ];
    world.write(vec![with(updated, of_instance)]).await;
    let projection = world.projection(thread_id).await;
    assert_eq!(stored_extension_statuses(&projection), &statuses);
    world.close(&session).await.unwrap();
    let projection = world.projection(thread_id).await;
    assert_eq!(stored_extension_statuses(&projection), &json!([]));

    let replacement = world.open(thread_id, &session).await;
    let mut replacement_client = replacement.subscribe_events().unwrap().await.unwrap();
    let new_queue = world.events_of(&session);
    let stale = json!([{ "key": "stale", "text": "Old session" }]);
    old_queue.offer(session_with(&opened, &stale));
    let new = json!([{ "key": "new", "text": "New session" }]);
    new_queue.offer(session_with(&replacement.provider_session(), &new));
    assert!(replacement_client.events.next().await.unwrap().is_ok());
    let projection = world.projection(thread_id).await;
    assert_eq!(stored_extension_statuses(&projection), &new);
    assert_eq!(projection["messages"], json!([]));
    assert_eq!(projection["turnItems"], json!([]));
}

#[tokio::test]
async fn persists_session_scoped_requests_and_recovered_commands_without_a_run() {
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread:provider-session-manager-session-request";
    let other_thread_id = "thread:unattached-shell-owner";
    let session = world.create_thread(thread_id).await;
    world.create_thread(other_thread_id).await;
    let provider_thread = world.provider_thread(thread_id, &session, "native-thread");
    world.open(thread_id, &session).await;
    let pending = pending_runtime_request(&world, thread_id, &session, &provider_thread);
    let shell_id = "sh_recovered";
    let now = world.now();
    let command = json!({
        "id": derive::turn_item_from_provider_item(DRIVER, shell_id),
        "threadId": thread_id,
        "runId": null,
        "nodeId": null,
        "providerThreadId": provider_thread["id"],
        "providerTurnId": null,
        "nativeItemRef": { "driver": DRIVER, "nativeId": shell_id, "strength": "strong" },
        "parentItemId": null,
        "ordinal": 0,
        "status": "running",
        "title": null,
        "startedAt": now,
        "completedAt": null,
        "updatedAt": now,
        "type": "command_execution",
        "input": "echo retained",
        "output": "retained",
    });
    let anchored_id = derive::turn_item_from_provider_item(DRIVER, "sh_anchored");
    let anchored_run_id = derive::run(thread_id, 1);
    let anchored = with(
        command.clone(),
        [
            ("id", json!(anchored_id)),
            ("runId", json!(anchored_run_id)),
        ],
    );
    let completed = with(
        command.clone(),
        [
            ("status", json!("completed")),
            ("output", json!("retained\nfinished")),
            ("completedAt", json!(now)),
        ],
    );
    let item = |turn_item: Value| {
        json!({
            "type": "turn_item.updated",
            "driver": DRIVER,
            "turnItem": turn_item,
            "sessionScoped": true,
        })
    };
    let thread = |key: &str, value: Value| {
        json!({
            "type": "provider_thread.updated",
            "driver": DRIVER,
            "providerThread": with(provider_thread.clone(), [(key, value)]),
            "sessionScoped": true,
        })
    };
    let task = json!({ "taskId": shell_id, "kind": "command" });
    let after_sequence = world
        .sink
        .latest_sequence(Some(thread_id.to_owned()))
        .await
        .unwrap();
    let stored = world.sink.stream(StreamInput {
        thread_id: Some(thread_id.to_owned()),
        after_sequence: Some(after_sequence),
        ..StreamInput::default()
    });
    let requests = stored.filter_map(|stored| async move {
        let event = &stored.unwrap()["event"];
        let of_request = match event["type"].as_str().unwrap() {
            "runtime-request.updated" | "node.updated" => true,
            "turn-item.updated" => event["payload"]["type"] == "approval_request",
            _ => false,
        };
        of_request.then(|| event["type"].as_str().unwrap().to_owned())
    });
    let persisted = tokio::spawn(requests.take(3).collect::<Vec<_>>());
    let queue = world.events_of(&session);
    let events = [
        item(anchored),
        item(command.clone()),
        thread("pendingBackgroundTasks", json!([task])),
        item(completed),
        thread("pendingBackgroundTasks", json!([])),
        item(with(
            command.clone(),
            [("threadId", json!(other_thread_id))],
        )),
        thread("appThreadId", json!(other_thread_id)),
    ];
    for event in events.into_iter().chain(pending.provider_events) {
        queue.offer(event);
    }
    let mut persisted = persisted.await.unwrap();
    persisted.sort();
    assert_eq!(
        persisted,
        [
            "node.updated",
            "runtime-request.updated",
            "turn-item.updated"
        ]
    );

    let projection = world.projection(thread_id).await;
    let request = find(&projection["runtimeRequests"], &pending.request_id);
    let node = find(&projection["nodes"], &pending.node_id);
    let mut turn_items = projection["turnItems"].as_array().unwrap().iter();
    let turn_item = turn_items
        .find(|item| item["type"] == "approval_request" && item["requestId"] == request["id"])
        .unwrap();
    let recovered = find(&projection["turnItems"], command["id"].as_str().unwrap());
    assert_eq!(recovered["runId"], Value::Null);
    assert_eq!(recovered["status"], "completed");
    assert_eq!(recovered["output"], "retained\nfinished");
    let stored_thread = find(
        &projection["providerThreads"],
        provider_thread["id"].as_str().unwrap(),
    );
    assert_eq!(stored_thread["pendingBackgroundTasks"], json!([]));
    let anchored = find(&projection["turnItems"], &anchored_id);
    assert_eq!(anchored["runId"], anchored_run_id.as_str());
    assert_eq!(anchored["output"], "retained");
    assert_eq!(projection["runs"], json!([]));
    let unrelated = world.projection(other_thread_id).await;
    assert_eq!(unrelated["turnItems"], json!([]));
    assert_eq!(unrelated["providerThreads"], json!([]));
    assert_eq!(request["status"], "pending");
    assert_eq!(request["providerTurnId"], Value::Null);
    assert_eq!(node["runId"], Value::Null);
    assert_eq!(node["status"], "waiting");
    assert_eq!(turn_item["runId"], Value::Null);
    assert_eq!(turn_item["status"], "waiting");
}

fn suggestion(thread_id: &str, text: &str) -> Value {
    json!({
        "type": "prompt_suggestion.updated",
        "driver": DRIVER,
        "threadId": thread_id,
        "runId": derive::run(thread_id, 1),
        "text": text,
    })
}

#[tokio::test]
async fn stops_serving_prompt_suggestions_once_a_thread_is_deleted() {
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-suggestion";
    let created = world.thread_created(thread_id, &ThreadCreated::default());
    let session = allocate::provider_session(INSTANCE, thread_id);
    world.write(vec![created.clone()]).await;
    world.open(thread_id, &session).await;
    let queue = world.events_of(&session);
    let mut received = world.manager.subscribe_prompt_suggestion(thread_id);
    assert_eq!(received.next().await, Some(None));

    queue.offer(suggestion(thread_id, "add tests"));
    let expected = json!({ "runId": derive::run(thread_id, 1), "text": "add tests" });
    assert_eq!(received.next().await, Some(Some(expected)));

    let payload = with(
        created["payload"].clone(),
        [("deletedAt", json!(world.now()))],
    );
    let deleted = world.event("thread.deleted", thread_id, payload);
    world.write(vec![deleted]).await;
    // A late Codex sample can land after deletion; the open subscription must drop it.
    queue.offer(suggestion(thread_id, "ship it"));
    assert_eq!(received.next().await, Some(None));
}

/// A turn whose provider announces a retry, in a session with a subscriber.
struct RetryingTurn {
    world: World,
    session: String,
    runtime: Arc<dyn ProviderAdapterV2SessionRuntime>,
    provider_thread_id: String,
    provider_turn_id: String,
    failure: OrchestrationV2ProviderFailure,
    started_at: String,
    queue: EventQueue,
    /// The events that reached the subscriber.
    published: Queue<Value>,
}

const RETRY_THREAD: &str = "thread-provider-session-manager-retry-stall";
const RETRY: OrchestrationV2ProviderRetry = OrchestrationV2ProviderRetry {
    attempt: 2,
    max_attempts: Some(5),
    retry_delay_ms: Some(60_000),
};
/// The stall window is 15 minutes plus the provider's announced retry delay.
const STALL_WINDOW: i64 = 16 * MINUTE;

impl RetryingTurn {
    async fn new(interrupt_turn: Hook<()>) -> Self {
        let world = LayerTest {
            idle_timeout_ms: Some(60 * MINUTE),
            interrupt_turn: Some(interrupt_turn),
            ..LayerTest::default()
        }
        .build();
        let session = world.create_thread(RETRY_THREAD).await;
        let provider_thread = world.provider_thread(RETRY_THREAD, &session, "native-thread");
        let provider_thread_id = provider_thread["id"].as_str().unwrap().to_owned();
        let updated = world.event("provider-thread.updated", RETRY_THREAD, provider_thread);
        world.write(vec![updated]).await;
        let runtime = world.open(RETRY_THREAD, &session).await;
        let subscription = runtime.subscribe_events().unwrap().await.unwrap();
        let published = Queue::default();
        tokio::spawn({
            let published = published.clone();
            (subscription.events).for_each(move |event| {
                // An error is the end of the session.
                if let Ok(event) = event {
                    published.offer(serde_json::to_value(event).unwrap());
                }
                async {}
            })
        });
        Self {
            queue: world.events_of(&session),
            started_at: world.now(),
            failure: make_provider_failure(&ProviderFailureInput {
                message: Some("Rate limit exceeded"),
                code: Some("rate_limited"),
                class: Some(OrchestrationV2ProviderFailureClass::UsageLimit),
                retryable: Some(true),
                ..ProviderFailureInput::default()
            }),
            provider_turn_id: derive::provider_turn(DRIVER, "retry-stall-turn"),
            world,
            session,
            runtime,
            provider_thread_id,
            published,
        }
    }

    fn retry_item(&self, status: RetryTurnItemStatus) -> Value {
        let turn_item = make_provider_retry_turn_item(&ProviderRetryTurnItemInput {
            id: None,
            driver: DRIVER,
            thread_id: RETRY_THREAD,
            run_id: None,
            node_id: None,
            provider_thread_id: &self.provider_thread_id,
            provider_turn_id: &self.provider_turn_id,
            item_ordinal: 3,
            failure: &self.failure,
            retry: &RETRY,
            status,
            started_at: &self.started_at,
            updated_at: &self.started_at,
        });
        json!({ "type": "turn_item.updated", "driver": DRIVER, "turnItem": turn_item })
    }

    /// Something else that the provider reports of a thread.
    fn output(&self, thread_id: &str) -> Value {
        let native_item_id = format!("retry-stall-output-{thread_id}");
        json!({
            "type": "turn_item.updated",
            "driver": DRIVER,
            "turnItem": {
                "id": derive::turn_item_from_provider_item(DRIVER, &native_item_id),
                "threadId": thread_id,
                "runId": null,
                "nodeId": null,
                "providerThreadId": self.provider_thread_id,
                "providerTurnId": self.provider_turn_id,
                "nativeItemRef": null,
                "parentItemId": null,
                "ordinal": 4,
                "type": "compaction",
                "driver": DRIVER,
                "status": "running",
                "title": "Compacting context",
                "startedAt": self.started_at,
                "completedAt": null,
                "updatedAt": self.started_at,
            },
        })
    }

    fn turn_updated(&self, status: &str) -> Value {
        json!({
            "type": "provider_turn.updated",
            "driver": DRIVER,
            "threadId": RETRY_THREAD,
            "providerTurn": {
                "id": self.provider_turn_id,
                "providerThreadId": self.provider_thread_id,
                "nodeId": derive::root_node(&derive::run(RETRY_THREAD, 1)),
                "runAttemptId": null,
                "nativeTurnRef": null,
                "ordinal": 1,
                "status": status,
                "startedAt": self.started_at,
                "completedAt": self.started_at,
            },
        })
    }

    fn terminal(&self, status: &str) -> Value {
        let terminal = self.world.turn_terminal(&self.provider_thread_id, 1);
        with(
            terminal,
            [
                ("providerTurnId", json!(self.provider_turn_id)),
                ("status", json!(status)),
            ],
        )
    }

    /// The terminal of a turn that was stopped because its retry stalled.
    fn stalled_terminal(&self) -> Value {
        json!({
            "type": "turn.terminal",
            "driver": DRIVER,
            "providerThreadId": self.provider_thread_id,
            "providerTurnId": self.provider_turn_id,
            "runOrdinal": 1,
            "failureItemOrdinal": 3,
            "failureItemId": self.retry_item(RetryTurnItemStatus::Running)["turnItem"]["id"],
            "status": "failed",
            "failure": with(json!(self.failure), [("retryable", json!(false))]),
            "retry": RETRY,
            "retryStartedAt": self.started_at,
            "threadDisposition": "reusable",
        })
    }

    /// Answers the event as the subscriber got it.
    async fn publish(&self, event: Value) -> Value {
        self.queue.offer(event);
        self.published.take().await
    }

    async fn announce_retry(&self) {
        let announced = self.retry_item(RetryTurnItemStatus::Running);
        assert_eq!(self.publish(announced.clone()).await, announced);
    }

    fn interrupt_count(&self) -> usize {
        self.world.provider.state().interrupt_count
    }
}

#[tokio::test]
async fn fails_a_turn_whose_provider_retry_never_resumes() {
    let interrupted = Latch::default();
    let turn = RetryingTurn::new(hook({
        let interrupted = interrupted.clone();
        move || {
            interrupted.open();
            async {}
        }
    }))
    .await;
    let clock = &turn.world.clock;
    turn.announce_retry().await;
    clock.adjust(15 * MINUTE).await;
    assert_eq!(turn.interrupt_count(), 0);
    // Output on the retry's thread proves the provider is alive, so a new window starts.
    turn.publish(turn.output(RETRY_THREAD)).await;
    clock.adjust(MINUTE).await;
    // Another thread's output lets the timer start its next wait and does not count.
    let other_thread = "thread-provider-session-manager-retry-stall-other";
    turn.publish(turn.output(other_thread)).await;
    clock.adjust(15 * MINUTE).await;
    assert_eq!(turn.interrupt_count(), 0);
    clock.adjust(MINUTE).await;
    interrupted.wait().await;
    let stopped = turn.retry_item(RetryTurnItemStatus::Interrupted);
    assert_eq!(turn.publish(stopped.clone()).await, stopped);
    let provider_turn = turn.publish(turn.turn_updated("interrupted")).await;
    assert_eq!(provider_turn, turn.turn_updated("failed"));
    let terminal = turn.publish(turn.terminal("interrupted")).await;
    assert_eq!(terminal, turn.stalled_terminal());
    turn.queue
        .offer(turn.world.session_updated(&turn.runtime, "stopped"));
    turn.queue.end();
    assert_eq!(turn.world.provider.unloads.take().await, "close");
    assert!(turn.world.get(&turn.session).await.is_none());
    assert_eq!(turn.interrupt_count(), 1);
}

/// The rest checks what the TypeScript suite leaves to Effect or does not reach.
#[tokio::test]
async fn a_slow_stop_of_a_stalled_retry_does_not_hold_up_the_events_after_it() {
    let (stopping, answer, answered) = (Latch::default(), Latch::default(), Latch::default());
    let turn = RetryingTurn::new(hook({
        let (stopping, answer, answered) = (stopping.clone(), answer.clone(), answered.clone());
        move || {
            let (answer, answered) = (answer.wait(), answered.clone());
            stopping.open();
            async move {
                answer.await;
                answered.open();
            }
        }
    }))
    .await;
    turn.announce_retry().await;
    turn.world.clock.adjust(STALL_WINDOW).await;
    stopping.wait().await;
    let output = turn.output(RETRY_THREAD);
    assert_eq!(turn.publish(output.clone()).await, output);
    let stopped = turn.retry_item(RetryTurnItemStatus::Interrupted);
    assert_eq!(turn.publish(stopped.clone()).await, stopped);
    let provider_turn = turn.publish(turn.turn_updated("interrupted")).await;
    assert_eq!(provider_turn, turn.turn_updated("failed"));
    let terminal = turn.publish(turn.terminal("interrupted")).await;
    assert_eq!(terminal, turn.stalled_terminal());
    // The end it caused did not interrupt the stop either.
    assert!(!answered.is_open());
    answer.open();
    answered.wait().await;
    // The turn is over, so its next end is reported as it is.
    let terminal = turn.terminal("interrupted");
    assert_eq!(turn.publish(terminal.clone()).await, terminal);
}

#[tokio::test]
async fn a_stop_that_times_out_still_ends_the_turn_with_the_failure_of_its_retry() {
    let turn = RetryingTurn::new(hook(std::future::pending)).await;
    turn.announce_retry().await;
    turn.world.clock.adjust(STALL_WINDOW).await;
    assert_eq!(turn.interrupt_count(), 1);
    (turn.world.clock)
        .adjust(PROVIDER_INTERRUPT_TIMEOUT_MS)
        .await;
    let provider_turn = turn.publish(turn.turn_updated("cancelled")).await;
    assert_eq!(provider_turn, turn.turn_updated("failed"));
    let terminal = turn.publish(turn.terminal("cancelled")).await;
    assert_eq!(terminal, turn.stalled_terminal());
}

#[tokio::test]
async fn a_stop_that_fails_leaves_the_end_of_the_turn_as_it_is() {
    let turn = RetryingTurn::new(hook(std::future::pending)).await;
    turn.announce_retry().await;
    turn.world.clock.adjust(STALL_WINDOW).await;
    (turn.world.clock)
        .adjust(PROVIDER_INTERRUPT_TIMEOUT_MS)
        .await;
    turn.announce_retry().await;
    let damage = "UPDATE orchestration_v2_projection_provider_threads SET payload_json = '{}'";
    let damaged = turn.world.projections.run(|sql| sql.execute(damage, []));
    assert_eq!(damaged.await.unwrap(), 1);
    turn.world.clock.adjust(STALL_WINDOW).await;
    assert_eq!(turn.interrupt_count(), 1);
    for event in [
        turn.turn_updated("interrupted"),
        turn.terminal("interrupted"),
    ] {
        assert_eq!(turn.publish(event.clone()).await, event);
    }
}

#[tokio::test]
async fn a_turn_that_goes_on_or_ends_in_time_is_not_stopped() {
    let ends: [fn(&RetryingTurn) -> Value; 4] = [
        |turn| turn.retry_item(RetryTurnItemStatus::Completed),
        |turn| turn.turn_updated("completed"),
        |turn| turn.terminal("completed"),
        |turn| turn.terminal("interrupted"),
    ];
    for end in ends {
        let turn = RetryingTurn::new(hook(|| async {})).await;
        turn.announce_retry().await;
        turn.world.clock.adjust(STALL_WINDOW - 1).await;
        let event = end(&turn);
        assert_eq!(turn.publish(event.clone()).await, event);
        turn.world.clock.adjust(2 * STALL_WINDOW).await;
        assert_eq!(turn.interrupt_count(), 0, "{event}");
    }
}

#[tokio::test]
async fn a_new_retry_of_the_turn_gets_a_window_of_its_own() {
    let turn = RetryingTurn::new(hook(|| async {})).await;
    turn.announce_retry().await;
    turn.world.clock.adjust(STALL_WINDOW - 1).await;
    turn.announce_retry().await;
    turn.world.clock.adjust(STALL_WINDOW - 1).await;
    assert_eq!(turn.interrupt_count(), 0);
    turn.world.clock.adjust(1).await;
    assert_eq!(turn.interrupt_count(), 1);
}

#[tokio::test]
async fn a_stall_timer_that_already_fired_finds_what_the_pump_tracked_before_it() {
    let turn = RetryingTurn::new(hook(|| async {})).await;
    let event = |event: Value| serde_json::from_value(event).unwrap();
    let announced = || event(turn.retry_item(RetryTurnItemStatus::Running));
    let mut stalls = RetryStalls::default();
    let first = stalls.track_provider_retry(announced()).armed.unwrap();
    stalls.track_provider_retry(event(turn.output(RETRY_THREAD)));
    assert_eq!(stalls.after_window(&first), AfterWindow::Active);
    let second = stalls.track_provider_retry(announced()).armed.unwrap();
    assert_eq!(stalls.after_window(&first), AfterWindow::Settled);
    stalls.track_provider_retry(event(turn.terminal("completed")));
    assert_eq!(stalls.after_window(&second), AfterWindow::Settled);

    let mut stalls = RetryStalls::default();
    let silent = stalls.track_provider_retry(announced()).armed.unwrap();
    stalls.track_provider_retry(event(turn.output("another-thread")));
    assert_eq!(stalls.after_window(&silent), AfterWindow::Stalled);
}

struct OpenOnDrop(Latch);

impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        self.0.open();
    }
}

#[tokio::test]
async fn a_released_session_takes_the_stop_of_its_stalled_retry_along() {
    let dropped = Latch::default();
    let turn = RetryingTurn::new(hook({
        let dropped = dropped.clone();
        move || {
            let stopping = OpenOnDrop(dropped.clone());
            async move {
                std::future::pending::<()>().await;
                drop(stopping);
            }
        }
    }))
    .await;
    turn.announce_retry().await;
    turn.world.clock.adjust(STALL_WINDOW).await;
    assert_eq!(turn.interrupt_count(), 1);
    assert!(!dropped.is_open());
    turn.world.close(&turn.session).await.unwrap();
    dropped.wait().await;
}

#[tokio::test]
async fn prompt_suggestions_survive_a_restart_and_clear_on_the_next_turn() {
    let database = crate::sql_client::SqlClient::new(crate::event_sink::test_fixture::database());
    let world = LayerTest {
        projections: Some(database.clone()),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-restart-suggestion";
    world.create_thread(thread_id).await;
    let event = serde_json::from_value(suggestion(thread_id, "add tests")).unwrap();
    world.manager.manager.record_prompt_suggestion(&event).await;
    drop(world);

    let restarted = LayerTest {
        projections: Some(database.clone()),
        ..LayerTest::default()
    }
    .build();
    let expected = json!({ "runId": derive::run(thread_id, 1), "text": "add tests" });
    let mut received = restarted.manager.subscribe_prompt_suggestion(thread_id);
    assert_eq!(received.next().await, Some(Some(expected)));

    restarted
        .manager
        .manager
        .clear_prompt_suggestion(thread_id)
        .await;
    let mut after = restarted.manager.subscribe_prompt_suggestion(thread_id);
    assert_eq!(after.next().await, Some(None));
    drop(restarted);

    // The deletion was stored too.
    let again = LayerTest {
        projections: Some(database),
        ..LayerTest::default()
    }
    .build();
    let mut reads = again.manager.subscribe_prompt_suggestion(thread_id);
    assert_eq!(reads.next().await, Some(None));
}

#[tokio::test]
async fn keeps_the_prompt_suggestions_of_the_threads_updated_last() {
    let world = LayerTest::default().build();
    for thread_id in ["thread-kept", "thread-evicted"] {
        world.create_thread(thread_id).await;
    }
    let suggest = |thread_id: &str| {
        let event = serde_json::from_value(suggestion(thread_id, "go on")).unwrap();
        let store = &world.manager.manager.prompt_suggestions;
        store.update(&event);
    };
    let newest = async |thread_id: &str| {
        let mut suggestions = world.manager.subscribe_prompt_suggestion(thread_id);
        suggestions.next().await.unwrap()
    };
    suggest("thread-kept");
    suggest("thread-evicted");
    suggest("thread-kept");
    for other in 2..MAX_PROMPT_SUGGESTIONS {
        suggest(&format!("thread-{other}"));
    }
    assert!(newest("thread-kept").await.is_some());
    assert!(newest("thread-evicted").await.is_some());
    suggest("thread-one-too-many");
    assert!(newest("thread-kept").await.is_some());
    assert!(newest("thread-evicted").await.is_none());
}
