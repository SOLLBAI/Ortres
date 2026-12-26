//! Releases: what they store, and how often they try.

use super::super::test_fixture::*;
use super::*;

#[tokio::test]
async fn releases_sessions_when_provider_event_streams_fail() {
    let release_recorded = Latch::default();
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        fail_event_stream: true,
        sink: Some(SinkHook::ReleaseRecorded(release_recorded.clone())),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread:provider-session-manager-stream-error";
    let session = world.create_thread(thread_id).await;
    world.open(thread_id, &session).await;
    release_recorded.wait().await;

    assert!(world.get(&session).await.is_none());
    assert_eq!(world.provider.state().close_count, 1);
    let projection = world.projection(thread_id).await;
    let sessions = projection["providerSessions"].as_array().unwrap();
    let stored = sessions.last().unwrap();
    assert_eq!(stored["status"], "error");
    assert_eq!(
        stored["lastError"],
        "The provider event stream closed unexpectedly. Retry the turn; if it keeps failing, \
         check the provider and server logs."
    );
}

/// The rest checks what the TypeScript suite leaves to Effect.
#[tokio::test]
async fn a_shutdown_waits_for_every_session_but_not_for_a_close_that_hangs() {
    let hanging = Latch::default();
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        hang_session_scope_close: Some(hanging.clone()),
        ..LayerTest::default()
    }
    .build();
    for thread_id in ["thread-1", "thread-2"] {
        let session = world.create_thread(thread_id).await;
        world.open(thread_id, &session).await;
    }
    let closing = tokio::spawn(world.manager.close_layer());
    hanging.wait().await;
    settle().await;
    assert!(!closing.is_finished());
    world.clock.adjust(RELEASE_SCOPE_CLOSE_TIMEOUT_MS).await;
    closing.await.unwrap();
    for thread_id in ["thread-1", "thread-2"] {
        let stored = &world.projection(thread_id).await["providerSessions"][0];
        assert_eq!(stored["status"], "stopped");
        assert_eq!(stored["lastError"], Value::Null);
    }
}

#[tokio::test]
async fn a_release_goes_on_when_its_caller_goes_away() {
    let hanging = Latch::default();
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        hang_session_scope_close: Some(hanging.clone()),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread("thread-1").await;
    let runtime = world.open("thread-1", &session).await;
    let closing = tokio::spawn(world.close(&session));
    hanging.wait().await;
    closing.abort();
    world.clock.adjust(RELEASE_SCOPE_CLOSE_TIMEOUT_MS).await;
    let stored = &world.projection("thread-1").await["providerSessions"][0];
    assert_eq!(stored["status"], "stopped");
    // The runtime a caller kept answers, but no longer reaches a provider.
    assert_eq!(runtime.provider_session()["status"], "ready");
}
