//! What Effect does for the manager and the TypeScript suite does not check, where it crosses the
//! parts the other files are about.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use futures::StreamExt;
use futures::future::BoxFuture;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;

use super::super::admission::{AdmitInput, Admitted};
use super::super::release_entry::ReleaseEntryInput;
use super::super::test_fixture::*;
use super::*;
use crate::session_admission::{HostMemory, estimated_process_bytes};

/// An open whose handshake waits once the latch `hold` is open: `(before_open, started, finish)`.
fn held_handshake(hold: &Latch) -> (BeforeOpen, Latch, Latch) {
    let (started, finish) = (Latch::default(), Latch::default());
    let before_open = before_open({
        let (hold, started, finish) = (hold.clone(), started.clone(), finish.clone());
        move |_| {
            let holds = hold.is_open();
            let (started, finish) = (started.clone(), finish.clone());
            async move {
                if holds {
                    started.open();
                    finish.wait().await;
                }
            }
        }
    });
    (before_open, started, finish)
}

/// An open that needs a process of its own.
fn another_process() -> AdmitInput {
    AdmitInput {
        instance_id: INSTANCE.to_owned(),
        driver: DRIVER.to_owned(),
        provider_session_id: "provider-session:2".to_owned(),
        cwd: cwd(),
        supports_shared_processes: false,
        on_waiting: None,
    }
}

#[tokio::test]
async fn a_process_that_becomes_live_during_the_memory_reading_still_counts() {
    let hold = Latch::default();
    hold.open();
    let (before_open, started, finish) = held_handshake(&hold);
    let host_memory = FakeHostResources::new(HostMemory {
        available_memory_bytes: 1 << 40,
        total_memory_bytes: 1 << 40,
    });
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        max_live_sessions: Some(1),
        before_open: Some(before_open),
        host_memory: Some(Arc::clone(&host_memory)),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread("thread-1").await;
    let opening = tokio::spawn(world.opening("thread-1", &session));
    started.wait().await;
    let (reading, finish_reading) = host_memory.hold_next_read();
    let manager = Arc::clone(&world.manager.manager);
    let second = tokio::spawn(async move { manager.try_admit(&another_process(), false, 0).await });
    reading.wait().await;
    finish.open();
    opening.await.unwrap().unwrap();
    finish_reading.open();
    let Admitted::No { live_processes, .. } = second.await.unwrap() else {
        panic!("the cap is one process");
    };
    assert_eq!(live_processes, 1);
}

#[tokio::test]
async fn a_session_that_finishes_opening_during_the_shutdown_ends_with_the_layer() {
    let hold = Latch::default();
    let (before_open, started, finish) = held_handshake(&hold);
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        before_open: Some(before_open),
        ..LayerTest::default()
    }
    .build();
    let first = world.create_thread("thread-1").await;
    let second = world.create_thread("thread-2").await;
    world.open("thread-1", &first).await;
    hold.open();
    let opening = tokio::spawn(world.opening("thread-2", &second));
    started.wait().await;
    let live = world.manager.manager.sessions.get(&first).unwrap();
    let storing_a_request = live.request_event_permit.lock().await;
    let closing = tokio::spawn(world.manager.close_layer());
    settle().await;
    finish.open();
    opening.await.unwrap().unwrap();
    drop(storing_a_request);
    closing.await.unwrap();

    assert_eq!(world.provider.state().close_count, 2);
    assert!(!world.manager.is_live(&second));
    let stored = &world.projection("thread-2").await["providerSessions"][0];
    assert_eq!(stored["status"], "stopped");
}

#[tokio::test]
async fn a_failed_subscription_is_over_before_its_consumer_lets_go_of_it() {
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread("thread-1").await;
    world.open("thread-1", &session).await;
    let live = world.manager.manager.sessions.get(&session).unwrap();
    let mut events = live.event_subscribers.subscribe().events;
    let drained = Latch::default();
    let after_drain: Hook<()> = hook({
        let drained = drained.clone();
        move || {
            drained.open();
            async {}
        }
    });
    let error = ProviderAdapterV2Error::SessionStopped {
        driver: DRIVER.to_owned(),
    };
    live.event_subscribers.fail(&error, &after_drain);
    settle().await;
    assert!(!drained.is_open());
    assert_eq!(events.next().await, Some(Err(error)));
    settle().await;
    assert!(drained.is_open());
    assert_eq!(events.next().await, None);
}

#[tokio::test]
async fn a_panic_in_the_close_of_an_adapter_still_ends_its_session() {
    let closes = Arc::new(AtomicBool::new(false));
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        before_close: Some(hook({
            let closes = Arc::clone(&closes);
            move || {
                closes.store(true, Ordering::SeqCst);
                async { panic!("the adapter broke") }
            }
        })),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread("thread-1").await;
    // A run holds on to its session.
    let _runtime = world.open("thread-1", &session).await;
    let error = world.close(&session).await.unwrap_err();
    assert_eq!(error.tag(), "ProviderSessionCloseError");
    assert!(closes.load(Ordering::SeqCst));
    settle().await;
    assert_eq!(world.provider.state().close_count, 1);
    assert_eq!(world.provider.event_streams_ended.poll(), Some(session));
}

/// A session with a one-second idle timeout whose turns start as `start_turn` says.
async fn session_that_starts_turns(
    start_turn: Hook<AdapterResult<()>>,
) -> (World, String, BoxFuture<'static, AdapterResult<()>>) {
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        start_turn: Some(start_turn),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread("thread-1").await;
    let runtime = world.open("thread-1", &session).await;
    let provider_thread = world.provider_thread("thread-1", &session, "native-thread");
    let turn = runtime.start_turn(world.turn_input("thread-1", &provider_thread, 1));
    (world, session, turn)
}

fn busy_turns(world: &World, session: &str) -> usize {
    let live = world.manager.manager.sessions.get(session).unwrap();
    live.busy_turns.len()
}

#[tokio::test]
async fn a_turn_whose_caller_goes_away_while_it_starts_no_longer_keeps_the_session() {
    let starting = Latch::default();
    let start_turn = hook({
        let starting = starting.clone();
        move || {
            starting.open();
            std::future::pending()
        }
    });
    let (world, session, turn) = session_that_starts_turns(start_turn).await;
    let turn = tokio::spawn(turn);
    starting.wait().await;
    world.clock.adjust(5000).await;
    assert_eq!(busy_turns(&world, &session), 1);
    turn.abort();
    world.manager.manager.owned.settled().await;
    assert_eq!(busy_turns(&world, &session), 0);
    world.clock.adjust(1000).await;
    assert!(!world.manager.is_live(&session));
}

#[tokio::test]
async fn a_turn_whose_start_panics_no_longer_keeps_the_session() {
    let start_turn = hook(|| async { panic!("the adapter broke") });
    let (world, session, turn) = session_that_starts_turns(start_turn).await;
    assert!(tokio::spawn(turn).await.unwrap_err().is_panic());
    assert_eq!(busy_turns(&world, &session), 0);
    world.clock.adjust(1000).await;
    assert!(!world.manager.is_live(&session));
}

#[tokio::test]
async fn an_attach_whose_caller_goes_away_is_undone_before_the_next_one_starts() {
    let pause = Arc::new(Pause::default());
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        sink: Some(SinkHook::PauseAttach(Arc::clone(&pause))),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread("thread-1").await;
    world.create_thread("thread-2").await;
    world.open("thread-1", &session).await;
    let attached = || {
        let live = world.manager.manager.sessions.get(&session).unwrap();
        live.attached_thread_ids
    };
    pause.arm();
    let attaching = tokio::spawn(world.opening("thread-2", &session));
    pause.paused.wait().await;
    assert_eq!(attached(), ["thread-1", "thread-2"]);
    attaching.abort();
    world.manager.manager.owned.settled().await;
    assert_eq!(attached(), ["thread-1"]);
    world.open("thread-2", &session).await;
    assert_eq!(attached(), ["thread-1", "thread-2"]);
    let stored = &world.projection("thread-2").await["providerSessions"][0];
    assert_eq!(stored["id"], *session);
    assert_eq!(world.provider.state().open_count, 1);
}

#[tokio::test]
async fn a_release_ends_the_session_then_stores_its_records_then_revokes_its_credential() {
    let (closing, finish_close, recorded) = (Latch::default(), Latch::default(), Latch::default());
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        before_close: Some(hook({
            let (closing, finish_close) = (closing.clone(), finish_close.clone());
            move || {
                let (closing, finish_close) = (closing.clone(), finish_close.clone());
                async move {
                    closing.open();
                    finish_close.wait().await;
                }
            }
        })),
        sink: Some(SinkHook::ReleaseRecorded(recorded.clone())),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread("thread-1").await;
    world.open("thread-1", &session).await;
    let manager = &world.manager.manager;
    let live = manager.sessions.get(&session).unwrap();
    let mut events = live.event_subscribers.subscribe().events;
    let reason = ProviderSessionReleaseReason::RuntimeError;
    let releasing = tokio::spawn(manager.release_entry(ReleaseEntryInput::new(&session, reason)));

    closing.wait().await;
    let storing_a_request = live.request_event_permit.lock().await;
    assert!(events.next().await.unwrap().is_err());
    settle().await;
    assert!(!recorded.is_open());

    finish_close.open();
    recorded.wait().await;
    settle().await;
    assert!(world.mcp_sessions.read("thread-1").is_some());

    drop(storing_a_request);
    releasing.await.unwrap().unwrap();
    assert!(world.mcp_sessions.read("thread-1").is_none());
}

#[tokio::test]
async fn a_release_asks_again_when_its_session_changed_while_it_asked() {
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread("thread-1").await;
    world.open("thread-1", &session).await;
    let manager = Arc::clone(&world.manager.manager);
    let asked = Arc::new(AtomicUsize::new(0));
    let keep_if: KeepIf = Arc::new({
        let (manager, session, asked) = (Arc::clone(&manager), session.clone(), Arc::clone(&asked));
        move || {
            let first = asked.fetch_add(1, Ordering::SeqCst) == 0;
            let (manager, session) = (Arc::clone(&manager), session.clone());
            Box::pin(async move {
                if first {
                    let live = manager.sessions.get(&session).unwrap();
                    assert!(manager.mark_busy(&live.runtime, "another turn").await);
                }
                !first
            })
        }
    });
    let released = manager.release_unless_busy(ReleaseUnlessBusyInput {
        provider_session_id: session.clone(),
        own_provider_thread_ids: Vec::new(),
        through_run_ordinal: 0,
        keep_if: Some(keep_if),
        reason: ProviderSessionReleaseReason::RuntimeError,
        detail: None,
    });
    assert!(!released.await.unwrap());
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert!(world.manager.is_live(&session));
}

#[tokio::test]
async fn a_process_that_just_opened_holds_its_memory_until_a_reading_can_show_it() {
    let room_for_two_but_a_byte = HostMemory {
        available_memory_bytes: 2 * estimated_process_bytes(DRIVER) - 1,
        total_memory_bytes: 0,
    };
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        host_memory: Some(FakeHostResources::new(room_for_two_but_a_byte)),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread("thread-1").await;
    world.open("thread-1", &session).await;
    let admits_another = async || {
        let input = another_process();
        let admitted = world.manager.manager.try_admit(&input, false, 0).await;
        matches!(admitted, Admitted::Yes(_))
    };
    world.clock.adjust(9_999).await;
    assert!(!admits_another().await);
    world.clock.adjust(1).await;
    assert!(admits_another().await);
}

#[tokio::test]
async fn the_idle_timer_of_a_closed_session_leaves_its_replacement_alone() {
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread("thread-1").await;
    world.open("thread-1", &session).await;
    world.clock.adjust(500).await;
    world.close(&session).await.unwrap();
    world.open("thread-1", &session).await;
    world.clock.adjust(999).await;
    assert!(world.manager.is_live(&session));
    world.clock.adjust(1).await;
    assert!(!world.manager.is_live(&session));
}

#[tokio::test]
async fn a_provider_that_ends_late_leaves_the_replacement_of_its_session_alone() {
    let closing = Latch::default();
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        before_close: Some(hook({
            let closing = closing.clone();
            move || {
                closing.open();
                std::future::pending()
            }
        })),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread("thread-1").await;
    world.open("thread-1", &session).await;
    let first_events = world.events_of(&session);
    world.clock.adjust(1000).await;
    closing.wait().await;
    world.open("thread-1", &session).await;
    assert_eq!(world.provider.state().open_count, 2);
    first_events.end();
    settle().await;
    assert!(world.manager.is_live(&session));
}

#[tokio::test]
async fn an_event_of_the_provider_gives_pinned_work_a_new_budget() {
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        max_idle_pin_ms: Some(3000),
        has_pending_background_work: Some(hook(|| async { true })),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread("thread-1").await;
    world.open("thread-1", &session).await;
    // The work pins the session from 1000 on.
    world.clock.adjust(3500).await;
    let provider_thread = world.provider_thread("thread-1", &session, "native-thread");
    world.events_of(&session).offer(json!({
        "type": "provider_thread.updated",
        "driver": DRIVER,
        "providerThread": provider_thread,
    }));
    settle().await;
    // From 4500 on, it pins the session again.
    world.clock.adjust(3999).await;
    assert!(world.manager.is_live(&session));
    world.clock.adjust(1).await;
    assert!(!world.manager.is_live(&session));
}

#[tokio::test]
async fn an_open_whose_caller_goes_away_while_its_attachment_is_stored_ends_the_session() {
    let pause = Arc::new(Pause::default());
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        sink: Some(SinkHook::PauseAttach(Arc::clone(&pause))),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread("thread-1").await;
    pause.arm();
    let opening = tokio::spawn(world.opening("thread-1", &session));
    pause.paused.wait().await;
    assert!(world.manager.is_live(&session));
    opening.abort();
    world.manager.manager.owned.settled().await;
    assert!(!world.manager.is_live(&session));
    assert_eq!(world.provider.state().close_count, 1);
    assert!(world.mcp_sessions.read("thread-1").is_none());
}
