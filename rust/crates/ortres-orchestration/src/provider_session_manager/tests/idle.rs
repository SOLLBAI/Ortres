//! Idle releases, and what holds them back.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::StreamExt;
use futures::future::BoxFuture;
use ortres_provider::adapter_event::ProviderAdapterV2Event;
use ortres_provider::provider_adapter_input::ProviderAdapterV2InterruptInput;
use ortres_provider::provider_core::server_id_allocator::derive;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2SessionRuntime;
use serde_json::{Value, json};

use super::super::test_fixture::*;
use super::*;
use crate::provider_commit_batch::BoxError;
use crate::provider_event_ingestor::normalize::with;

type Runtime = Arc<dyn ProviderAdapterV2SessionRuntime>;

/// A session with a one-second idle timeout whose first pending-work check waits for the gate:
/// `(world, check entered, gate)`.
fn first_check_waits() -> (World, Latch, Latch) {
    let first_check = AtomicBool::new(true);
    let (check_entered, check_gate) = (Latch::default(), Latch::default());
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        has_pending_background_work: Some(hook({
            let (entered, gate) = (check_entered.clone(), check_gate.clone());
            move || {
                let first = first_check.swap(false, Ordering::SeqCst);
                let (entered, gate) = (entered.clone(), gate.clone());
                async move {
                    if first {
                        entered.open();
                        gate.wait().await;
                    }
                    false
                }
            }
        })),
        ..LayerTest::default()
    }
    .build();
    (world, check_entered, check_gate)
}

#[tokio::test]
async fn does_not_idle_release_a_session_that_turns_busy_during_the_pending_work_check() {
    let (world, check_entered, check_gate) = first_check_waits();
    let thread_id = "thread:busy-during-check";
    let session = world.create_thread(thread_id).await;
    let runtime = world.open(thread_id, &session).await;
    let provider_thread = world.provider_thread(thread_id, &session, "native-thread");

    world.clock.adjust(1000).await;
    check_entered.wait().await;
    let turn = world.turn_input(thread_id, &provider_thread, 1);
    let turn = tokio::spawn(runtime.start_turn(turn));
    settle().await;
    check_gate.open();
    turn.await.unwrap().unwrap();
    settle().await;
    assert!(world.get(&session).await.is_some());
    assert_eq!(world.provider.state().close_count, 0);

    let provider_thread_id = provider_thread["id"].as_str().unwrap();
    world
        .events_of(&session)
        .offer(world.turn_terminal(provider_thread_id, 1));
    world.clock.adjust(1000).await;
    assert!(world.get(&session).await.is_none());
    assert_eq!(world.provider.state().close_count, 1);
}

/// The rest checks what the TypeScript suite leaves to Effect.
#[tokio::test]
async fn a_turn_that_starts_while_the_session_leaves_the_map_fails_instead_of_running() {
    let started = Queue::default();
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        start_turn: Some(hook({
            let started = started.clone();
            move || {
                started.offer(());
                async { Ok(()) }
            }
        })),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread("thread-1").await;
    let runtime = world.open("thread-1", &session).await;
    let provider_thread = world.provider_thread("thread-1", &session, "native-thread");
    let turn = world.turn_input("thread-1", &provider_thread, 1);
    // Whichever comes first wins: a turn on a live session, or none at all.
    let release = tokio::spawn(world.close(&session));
    let turn = tokio::spawn(runtime.start_turn(turn));
    release.await.unwrap().unwrap();
    let error = turn.await.unwrap().unwrap_err();
    assert_eq!(error.tag(), "ProviderAdapterTurnStartError");
    assert!(started.poll().is_none());
    assert_eq!(world.provider.state().close_count, 1);
}

#[tokio::test]
async fn activity_during_the_pending_work_check_starts_the_wait_again() {
    let (world, check_entered, check_gate) = first_check_waits();
    let session = world.create_thread("thread-1").await;
    world.open("thread-1", &session).await;
    world.clock.adjust(1000).await;
    check_entered.wait().await;
    world.get(&session).await.unwrap();
    check_gate.open();
    world.clock.adjust(999).await;
    assert!(world.manager.is_live(&session));
    world.clock.adjust(1).await;
    assert!(!world.manager.is_live(&session));
}

#[tokio::test]
async fn activity_moves_the_deadline_without_a_second_timer() {
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread("thread-1").await;
    world.open("thread-1", &session).await;
    world.clock.adjust(600).await;
    world.get(&session).await.unwrap();
    world.clock.adjust(600).await;
    assert!(world.manager.is_live(&session));
    world.clock.adjust(400).await;
    assert!(!world.manager.is_live(&session));
    let stored = &world.projection("thread-1").await["providerSessions"][0];
    assert_eq!(stored["status"], "stopped");
    assert_eq!(stored["updatedAt"], "1970-01-01T00:00:01.600Z");
}

const HOUR_MS: i64 = 60 * 60_000;

/// Two threads on one session of the provider instance.
async fn open_shared(world: &World, threads: [&str; 2]) -> (String, Runtime) {
    let session = derive::provider_session(INSTANCE);
    for thread_id in threads {
        world.create_thread(thread_id).await;
    }
    let runtime = world.open(threads[0], &session).await;
    world.open(threads[1], &session).await;
    (session, runtime)
}

/// The provider thread a case gives `threadId` under its own native thread.
fn own_provider_thread(world: &World, thread_id: &str, session: &str) -> Value {
    world.provider_thread(thread_id, session, &format!("native-{thread_id}"))
}

/// A start hook that hangs once it is told to; `(hold, held, hook)`.
fn holding_start() -> (Arc<AtomicBool>, Latch, Hook<AdapterResult<()>>) {
    let hold = Arc::new(AtomicBool::new(false));
    let held = Latch::default();
    let start = hook({
        let (hold, held) = (Arc::clone(&hold), held.clone());
        move || {
            let (hold, held) = (hold.load(Ordering::SeqCst), held.clone());
            async move {
                if hold {
                    held.open();
                    std::future::pending::<()>().await;
                }
                Ok(())
            }
        }
    });
    (hold, held, start)
}

/// `ProjectService` that finds every project until `pause` stops a lookup for good.
struct HeldProjects {
    projects: FakeProjects,
    pause: Pause,
}

impl ProviderSessionProjects for HeldProjects {
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, BoxError>> {
        Box::pin(async move {
            self.pause.hold_if_armed().await;
            self.projects.get_by_id(project_id).await
        })
    }
}

#[tokio::test]
async fn keeps_a_shared_session_busy_when_another_threads_start_is_stopped_early() {
    let project_id = "project-provider-session-manager-shared-stopped-start";
    let projects = Arc::new(HeldProjects {
        projects: FakeProjects {
            project_exists: true,
        },
        pause: Pause::default(),
    });
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        project_service: Some(Arc::clone(&projects) as _),
        server_settings: Some(FakeServerSettings::new(&json!({
            "projectSettingsOverrides": { project_id: { "enableAgentBrowserAccess": true } },
        }))),
        ..LayerTest::default()
    }
    .build();
    let thread_a = "thread-provider-session-manager-shared-stopped-a";
    let thread_b = "thread-provider-session-manager-shared-stopped-b";
    let created = ThreadCreated {
        project_id: Some(project_id),
        ..ThreadCreated::default()
    };
    let threads = [thread_a, thread_b].map(|id| world.thread_created(id, &created));
    world.write(threads.to_vec()).await;
    let session = derive::provider_session(INSTANCE);
    let runtime = world.open(thread_a, &session).await;
    world.open(thread_b, &session).await;
    let start = |thread_id: &str| {
        let provider_thread = own_provider_thread(&world, thread_id, &session);
        runtime.start_turn(world.turn_input(thread_id, &provider_thread, 1))
    };
    start(thread_b).await.unwrap();

    let detach = DetachProviderSessionInput {
        provider_session_id: session.clone(),
        thread_id: thread_a.to_owned(),
        ..DetachProviderSessionInput::default()
    };
    world.manager.detach(detach).await.unwrap();
    projects.pause.arm();
    let starting = tokio::spawn(start(thread_a));
    projects.pause.paused.wait().await;
    starting.abort();
    assert!(starting.await.unwrap_err().is_cancelled());

    world.clock.adjust(2000).await;
    assert!(world.get(&session).await.is_some());
    assert_eq!(world.provider.state().close_count, 0);
}

/// regression: #15571 an interrupted session start did not clean up
#[tokio::test]
async fn keeps_a_shared_session_busy_when_a_stopped_start_still_ends_its_turn() {
    // Like OpenCode2, a stopped start can still emit turn.terminal later.
    let (hold, held, start_turn) = holding_start();
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        start_turn: Some(start_turn),
        ..LayerTest::default()
    }
    .build();
    let thread_a = "thread-provider-session-manager-stopped-ended-a";
    let thread_b = "thread-provider-session-manager-stopped-ended-b";
    let (session, runtime) = open_shared(&world, [thread_a, thread_b]).await;
    let start = |thread_id: &str| {
        let provider_thread = own_provider_thread(&world, thread_id, &session);
        runtime.start_turn(world.turn_input(thread_id, &provider_thread, 1))
    };
    start(thread_b).await.unwrap();

    hold.store(true, Ordering::SeqCst);
    let starting = tokio::spawn(start(thread_a));
    held.wait().await;
    starting.abort();
    assert!(starting.await.unwrap_err().is_cancelled());

    let provider_thread = own_provider_thread(&world, thread_a, &session);
    let mut terminal = world.turn_terminal(provider_thread["id"].as_str().unwrap(), 1);
    terminal["providerTurnId"] = json!(derive::provider_turn(DRIVER, "native-turn-stopped-a"));
    world.events_of(&session).offer(terminal);

    world.clock.adjust(2000).await;
    assert!(world.get(&session).await.is_some());
    assert_eq!(world.provider.state().close_count, 0);
}

#[tokio::test]
async fn gives_up_on_a_provider_that_never_confirms_a_stop() {
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        interrupt_turn: Some(hook(std::future::pending::<()>)),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-unresponsive-stop";
    let session = world.create_thread(thread_id).await;
    let runtime = world.open(thread_id, &session).await;
    let input = ProviderAdapterV2InterruptInput {
        provider_thread: world.provider_thread(thread_id, &session, "native-thread"),
        provider_turn_id: derive::provider_turn(DRIVER, "native-turn-unresponsive"),
        request_runtime_restart: None,
    };
    let stopping = tokio::spawn(runtime.interrupt_turn(input));
    world.clock.adjust(PROVIDER_INTERRUPT_TIMEOUT_MS).await;
    let error = stopping.await.unwrap().unwrap_err();
    assert_eq!(error.tag(), "ProviderAdapterInterruptTimeoutError");
}

#[tokio::test]
async fn still_idles_out_a_session_release_unless_busy_kept() {
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-kept-idles";
    let session = derive::provider_session(INSTANCE);
    world.create_thread(thread_id).await;
    let runtime = world.open(thread_id, &session).await;
    let provider_thread = own_provider_thread(&world, thread_id, &session);
    let turn = world.turn_input(thread_id, &provider_thread, 1);
    runtime.start_turn(turn).await.unwrap();

    let release = ReleaseUnlessBusyInput {
        provider_session_id: session.clone(),
        own_provider_thread_ids: vec![provider_thread["id"].as_str().unwrap().to_owned()],
        through_run_ordinal: 1,
        keep_if: Some(hook(|| async { true })),
        reason: ProviderSessionReleaseReason::ManualShutdown,
        detail: None,
    };
    assert!(!world.manager.release_unless_busy(release).await.unwrap());
    assert!(world.manager.is_live(&session));
    // The stopped run 1 never reports its end.
    world.clock.adjust(2000).await;
    assert!(!world.manager.is_live(&session));
}

#[tokio::test]
async fn keeps_a_shared_session_a_sibling_is_busy_on_when_releasing() {
    let world = LayerTest {
        idle_timeout_ms: Some(HOUR_MS),
        ..LayerTest::default()
    }
    .build();
    let stopping = "thread-provider-session-manager-release-stopping";
    let sibling = "thread-provider-session-manager-release-sibling";
    let (session, runtime) = open_shared(&world, [stopping, sibling]).await;
    let start = |thread_id: &str| {
        let provider_thread = own_provider_thread(&world, thread_id, &session);
        runtime.start_turn(world.turn_input(thread_id, &provider_thread, 1))
    };
    start(sibling).await.unwrap();
    let release = async |own: &str| {
        let provider_thread = own_provider_thread(&world, own, &session);
        let input = ReleaseUnlessBusyInput {
            provider_session_id: session.clone(),
            own_provider_thread_ids: vec![provider_thread["id"].as_str().unwrap().to_owned()],
            through_run_ordinal: 1,
            keep_if: None,
            reason: ProviderSessionReleaseReason::ManualShutdown,
            detail: None,
        };
        world.manager.release_unless_busy(input).await.unwrap()
    };

    assert!(!release(stopping).await);
    assert!(world.manager.is_live(&session));
    assert!(release(sibling).await);
    assert!(!world.manager.is_live(&session));

    // A turn that starts on a runtime released meanwhile fails instead of running on it.
    let late = start(stopping).await.unwrap_err();
    assert_eq!(late.tag(), "ProviderAdapterTurnStartError");

    // Nor may it leave its turn busy on a replacement opened under the same id.
    world.open(sibling, &session).await;
    let late = start(stopping).await.unwrap_err();
    assert_eq!(late.tag(), "ProviderAdapterTurnStartError");
    assert!(release(sibling).await);
}

async fn releases_an_idle_session_after(supports_native_resume: bool, minutes: i64) {
    let mut capabilities = codex_capabilities();
    capabilities["turns"]["supportsNativeResume"] = json!(supports_native_resume);
    let world = LayerTest {
        capabilities: Some(capabilities),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-default-idle-timeout";
    let session = world.create_thread(thread_id).await;
    world.open(thread_id, &session).await;
    world.clock.adjust(minutes * 60_000 - 1000).await;
    assert!(world.manager.is_live(&session));
    world.clock.adjust(1000).await;
    assert!(!world.manager.is_live(&session));
}

#[tokio::test]
async fn releases_an_idle_session_with_native_resume_after_2_minutes() {
    releases_an_idle_session_after(true, 2).await;
}

#[tokio::test]
async fn releases_an_idle_session_with_no_native_resume_after_5_minutes() {
    releases_an_idle_session_after(false, 5).await;
}

/// `idleReleaseAroundRun`
async fn keeps_a_session_through_a_run_that_outlasts_the_idle_timeout(start: &str) {
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        ..LayerTest::default()
    }
    .build();
    let thread_id = format!("thread-{start}-outlasts-idle-timeout");
    let session = world.create_thread(&thread_id).await;
    let runtime = world.open(&thread_id, &session).await;
    let subscription = runtime.subscribe_events().unwrap().await.unwrap();
    let terminal = tokio::spawn(async move {
        let mut events = subscription.events;
        while let Some(event) = events.next().await {
            if matches!(event, Ok(ProviderAdapterV2Event::TurnTerminal(_))) {
                return true;
            }
        }
        false
    });
    let provider_thread = own_provider_thread(&world, &thread_id, &session);
    let mut input = world.turn_input(&thread_id, &provider_thread, 1);
    if start == "compactThread" {
        input.message.text = "/compact".to_owned();
        runtime.compact_thread(input).unwrap().await.unwrap();
    } else {
        let mut resume = serde_json::to_value(&input).unwrap();
        resume["messageId"] = resume["message"]["messageId"].clone();
        let resume = serde_json::from_value(resume).unwrap();
        runtime.resume_turn(resume).unwrap().await.unwrap();
    }

    // A running compaction or continuation can go minutes without a provider event.
    world.clock.adjust(2000).await;
    assert!(world.manager.is_live(&session));

    let mut event = world.turn_terminal(provider_thread["id"].as_str().unwrap(), 1);
    event["providerTurnId"] = json!(derive::provider_turn(
        DRIVER,
        &format!("native-turn-{start}")
    ));
    world.events_of(&session).offer(event);
    // The event pump marks the run idle before it publishes the event.
    assert!(terminal.await.unwrap());
    world.clock.adjust(2000).await;
    assert!(!world.manager.is_live(&session));
}

#[tokio::test]
async fn keeps_a_session_through_a_compaction_that_outlasts_the_idle_timeout() {
    keeps_a_session_through_a_run_that_outlasts_the_idle_timeout("compactThread").await;
}

#[tokio::test]
async fn keeps_a_session_through_a_manual_continuation_that_outlasts_the_idle_timeout() {
    keeps_a_session_through_a_run_that_outlasts_the_idle_timeout("resumeTurn").await;
}

async fn expires_idle_sessions_according_to(activity: &str) {
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-session-metadata-idle";
    let session = world.create_thread(thread_id).await;
    let runtime = world.open(thread_id, &session).await;
    let mut observed = runtime.subscribe_events().unwrap().await.unwrap().events;
    let queue = world.events_of(&session);
    let waiting = with(
        runtime.provider_session().clone(),
        [("status", json!("waiting"))],
    );
    let session_updated = |provider_session: Value| {
        json!({
            "type": "provider_session.updated",
            "driver": DRIVER,
            "providerSession": provider_session,
        })
    };
    let watching = |status: &str, text: &str| {
        let statuses = json!([{ "key": "watch", "text": text }]);
        with(
            waiting.clone(),
            [("status", json!(status)), ("extensionStatuses", statuses)],
        )
    };
    queue.offer(session_updated(waiting.clone()));
    observed.next().await.unwrap().unwrap();

    for text in ["Watching 1 file", "Watching 2 files"] {
        world.clock.adjust(300).await;
        queue.offer(session_updated(watching("waiting", text)));
        observed.next().await.unwrap().unwrap();
    }
    world.clock.adjust(300).await;
    let statuses = json!([{ "key": "watch", "text": "Watching 3 files" }]);
    queue.offer(if activity == "provider work" {
        json!({
            "type": "provider_thread.updated",
            "driver": DRIVER,
            "providerThread": world.provider_thread(thread_id, &session, "native-thread"),
        })
    } else {
        let status = if activity == "session status changes" {
            "ready"
        } else {
            "waiting"
        };
        session_updated(watching(status, "Watching 3 files"))
    });
    observed.next().await.unwrap().unwrap();
    let stored_statuses = async || {
        let projection = world.projection(thread_id).await;
        let sessions = projection["providerSessions"].as_array().unwrap();
        sessions.last().unwrap()["extensionStatuses"].clone()
    };
    if activity != "provider work" {
        assert_eq!(stored_statuses().await, statuses);
    }
    world.clock.adjust(100).await;
    assert_eq!(
        world.manager.is_live(&session),
        activity != "session metadata"
    );
    if activity != "session metadata" {
        world.clock.adjust(900).await;
    }
    assert!(world.get(&session).await.is_none());
    let projection = world.projection(thread_id).await;
    let sessions = projection["providerSessions"].as_array().unwrap();
    assert_eq!(sessions.last().unwrap()["status"], "stopped");
    assert_eq!(stored_statuses().await, json!([]));
    assert_eq!(world.provider.state().close_count, 1);
}

#[tokio::test]
async fn expires_idle_sessions_according_to_session_metadata() {
    expires_idle_sessions_according_to("session metadata").await;
}

#[tokio::test]
async fn expires_idle_sessions_according_to_session_status_changes() {
    expires_idle_sessions_according_to("session status changes").await;
}

#[tokio::test]
async fn expires_idle_sessions_according_to_provider_work() {
    expires_idle_sessions_according_to("provider work").await;
}
