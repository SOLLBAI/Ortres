//! Idle releases, and what holds them back.

use std::sync::atomic::{AtomicBool, Ordering};

use super::super::test_fixture::*;
use super::*;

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
