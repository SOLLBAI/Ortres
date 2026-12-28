//! Releases: what they store, and how often they try.

use std::sync::Arc;

use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_records::records::get_thread_records;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::json;

use super::super::test_fixture::sinks::{FailingReleaseWrites, FlakyReleaseWrites};
use super::super::test_fixture::*;
use super::detaching::{PendingRuntimeRequest, pending_runtime_request};
use super::*;

/// A new thread with a pending approval of the session, not yet opened.
async fn thread_with_pending_request(
    world: &World,
    thread_id: &str,
) -> (String, PendingRuntimeRequest) {
    let session = world.create_thread(thread_id).await;
    let request = pending_request(world, thread_id, &session);
    world.write(request.events.clone()).await;
    (session, request)
}

fn pending_request(
    world: &World,
    thread_id: &str,
    provider_session_id: &str,
) -> PendingRuntimeRequest {
    let provider_thread = world.provider_thread(thread_id, provider_session_id, "native-thread");
    pending_runtime_request(world, thread_id, provider_session_id, &provider_thread)
}

fn record<'a>(projection: &'a Value, collection: &str, id: &str) -> &'a Value {
    let records = projection[collection].as_array().unwrap();
    records.iter().find(|record| record["id"] == id).unwrap()
}

fn last<'a>(projection: &'a Value, collection: &str) -> &'a Value {
    projection[collection].as_array().unwrap().last().unwrap()
}

fn flaky_layer(flaky: &Arc<FlakyReleaseWrites>) -> World {
    LayerTest {
        idle_timeout_ms: Some(60_000),
        sink: Some(SinkHook::Flaky(Arc::clone(flaky))),
        ..LayerTest::default()
    }
    .build()
}

#[tokio::test]
async fn closes_every_live_session_for_a_provider_instance() {
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        ..LayerTest::default()
    }
    .build();
    let mut sessions = Vec::new();
    for thread_id in [
        "thread-provider-session-manager-logout-a",
        "thread-provider-session-manager-logout-b",
    ] {
        let session = world.create_thread(thread_id).await;
        world.open(thread_id, &session).await;
        sessions.push(session);
    }

    world.manager.close_instance(INSTANCE).await.unwrap();

    for session in &sessions {
        assert!(world.get(session).await.is_none());
    }
    assert_eq!(world.provider.state().close_count, 2);
    // Like Codex and Claude, the fake adapter never ends its event queue; release must still stop
    // the pump.
    let mut ended = vec![
        world.provider.event_streams_ended.take().await,
        world.provider.event_streams_ended.take().await,
    ];
    ended.sort();
    sessions.sort();
    assert_eq!(ended, sessions);
}

#[tokio::test]
async fn marks_pending_runtime_requests_non_live_on_release() {
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread:provider-session-manager-request-expire";
    let (session, pending) = thread_with_pending_request(&world, thread_id).await;
    let historical = pending_request(&world, thread_id, &session);
    let mut resolved = historical.events.clone();
    resolved[1]["payload"]["status"] = json!("resolved");
    resolved[1]["payload"]["resolvedAt"] = json!(world.now());
    world.write(resolved).await;
    let of_pending = ProjectionRecordFilter {
        node_ids: Some(vec![pending.node_id.clone()]),
        turn_item_request_ids: Some(vec![pending.request_id.clone()]),
        ..ProjectionRecordFilter::default()
    };
    let fields = [
        ProjectionRecordField::Nodes,
        ProjectionRecordField::TurnItems,
    ];
    let records = world
        .projections
        .read(|connection| get_thread_records(connection, thread_id, &fields, &of_pending))
        .await
        .unwrap();
    let item_ids: Vec<&Value> = records.turn_items.iter().map(|item| &item["id"]).collect();
    assert_eq!(item_ids, [&pending.events[2]["payload"]["id"]]);
    world.open(thread_id, &session).await;

    let release = ReleaseProviderSessionInput {
        provider_session_id: session,
        reason: ProviderSessionReleaseReason::RuntimeError,
        detail: Some("process exited".to_owned()),
    };
    world.manager.release(release).await.unwrap();

    let projection = world.projection(thread_id).await;
    let request = record(&projection, "runtimeRequests", &pending.request_id);
    assert_eq!(
        record(&projection, "runtimeRequests", &historical.request_id)["status"],
        "resolved"
    );
    let node = record(&projection, "nodes", request["nodeId"].as_str().unwrap());
    let items = projection["turnItems"].as_array().unwrap();
    let item = items
        .iter()
        .find(|item| item["type"] == "approval_request" && item["requestId"] == request["id"])
        .unwrap();
    assert_eq!(request["status"], "expired");
    assert_eq!(request["responseCapability"]["type"], "not_resumable");
    assert_eq!(node["status"], "failed");
    assert_eq!(item["status"], "failed");
}

#[tokio::test]
async fn retries_release_records_that_failed_to_persist() {
    let flaky = Arc::new(FlakyReleaseWrites::default());
    flaky.set_failing(FailingReleaseWrites::Session);
    let world = flaky_layer(&flaky);
    let thread_id = "thread-provider-session-manager-release-retry";
    let (session, _) = thread_with_pending_request(&world, thread_id).await;
    world.open(thread_id, &session).await;

    assert!(world.close(&session).await.is_err());
    flaky.failures.take().await;
    let after_close = world.projection(thread_id).await;
    assert_eq!(
        last(&after_close, "runtimeRequests")["responseCapability"]["type"],
        "not_resumable"
    );
    assert_eq!(last(&after_close, "providerSessions")["status"], "ready");

    world.clock.adjust(1000).await;
    flaky.failures.take().await;
    flaky.set_failing(FailingReleaseWrites::None);
    world.clock.adjust(1000).await;

    let after_retry = world.projection(thread_id).await;
    assert_eq!(last(&after_retry, "providerSessions")["status"], "stopped");
}

/// regression: #15048 runs got stuck after a failed session release
#[tokio::test]
async fn release_retries_leave_a_replacement_session_alone() {
    let flaky = Arc::new(FlakyReleaseWrites::default());
    let world = flaky_layer(&flaky);
    let thread_id = "thread-provider-session-manager-release-replacement";
    let (session, old) = thread_with_pending_request(&world, thread_id).await;
    world.open(thread_id, &session).await;
    flaky.set_failing(FailingReleaseWrites::SessionAndRequests);
    assert!(world.close(&session).await.is_err());
    flaky.failures.take().await;
    flaky.failures.take().await;
    flaky.set_failing(FailingReleaseWrites::None);

    world.clock.adjust(500).await;
    world.open(thread_id, &session).await;
    let new = pending_request(&world, thread_id, &session);
    world.write(new.events.clone()).await;
    let replacement = world.projection(thread_id).await;
    let replacement_status = last(&replacement, "providerSessions")["status"].clone();
    world.clock.adjust(500).await;

    let projection = world.projection(thread_id).await;
    let capability =
        |id: &str| record(&projection, "runtimeRequests", id)["responseCapability"]["type"].clone();
    assert_eq!(capability(&old.request_id), "not_resumable");
    assert_eq!(capability(&new.request_id), "live");
    assert_eq!(
        last(&projection, "providerSessions")["status"],
        replacement_status
    );
}

/// regression: #15048 runs got stuck after a failed session release
#[tokio::test]
async fn keeps_each_failed_release_s_cleanup() {
    let flaky = Arc::new(FlakyReleaseWrites::default());
    let world = flaky_layer(&flaky);
    let first_thread_id = "thread-provider-session-manager-release-each-a";
    let second_thread_id = "thread-provider-session-manager-release-each-b";
    let session = world.create_thread(first_thread_id).await;
    world.create_thread(second_thread_id).await;
    let second_request = pending_request(&world, second_thread_id, &session);
    world.write(second_request.events.clone()).await;
    let fail_release = async |failed_writes: usize| {
        flaky.set_failing(FailingReleaseWrites::SessionAndRequests);
        assert!(world.close(&session).await.is_err());
        for _ in 0..failed_writes {
            flaky.failures.take().await;
        }
        flaky.set_failing(FailingReleaseWrites::None);
    };

    world.open(first_thread_id, &session).await;
    world.open(second_thread_id, &session).await;
    fail_release(2).await;
    world.clock.adjust(500).await;
    world.open(first_thread_id, &session).await;
    fail_release(1).await;
    world.clock.adjust(500).await;

    let projection = world.projection(second_thread_id).await;
    assert_eq!(
        last(&projection, "runtimeRequests")["responseCapability"]["type"],
        "not_resumable"
    );
}

#[tokio::test]
async fn settles_a_request_the_event_pump_persists_during_release() {
    let (paused, resume) = (Latch::default(), Latch::default());
    let flaky = Arc::new(FlakyReleaseWrites {
        pause_request_writes: Some((paused.clone(), resume.clone())),
        ..FlakyReleaseWrites::default()
    });
    let world = flaky_layer(&flaky);
    let thread_id = "thread-provider-session-manager-release-pump";
    let session = world.create_thread(thread_id).await;
    world.open(thread_id, &session).await;
    let created_at = format_iso_millis(world.clock.now() + 1000);
    let mut pending = pending_request(&world, thread_id, &session);
    pending.provider_events[0]["runtimeRequest"]["createdAt"] = json!(created_at);
    pending.provider_events[1]["node"]["startedAt"] = json!(created_at);
    for key in ["startedAt", "updatedAt"] {
        pending.provider_events[2]["turnItem"][key] = json!(created_at);
    }
    let events = world.events_of(&session);
    for event in &pending.provider_events {
        events.offer(event.clone());
    }
    paused.wait().await;
    let closed = tokio::spawn(world.close(&session));
    world.clock.adjust(1000).await;
    resume.open();
    closed.await.unwrap().unwrap();

    let projection = world.projection(thread_id).await;
    let request = record(&projection, "runtimeRequests", &pending.request_id);
    assert_eq!(request["responseCapability"]["type"], "not_resumable");
}

async fn preserves_questions_only_for_server_shutdown(reason: ProviderSessionReleaseReason) {
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread:provider-session-manager-request-expire";
    let session = world.create_thread(thread_id).await;
    let mut pending = pending_request(&world, thread_id, &session);
    pending.events[1]["payload"]["kind"] = json!("user_input");
    pending.events[2]["payload"]["type"] = json!("user_input_request");
    pending.events[2]["payload"]["questions"] = json!([
        { "id": "color", "header": "Color", "question": "Which color?", "options": [] },
    ]);
    world.write(pending.events).await;
    world.open(thread_id, &session).await;
    let release = ReleaseProviderSessionInput {
        provider_session_id: session,
        reason,
        detail: None,
    };
    world.manager.release(release).await.unwrap();

    let projection = world.projection(thread_id).await;
    let request = last(&projection, "runtimeRequests");
    let node = record(&projection, "nodes", request["nodeId"].as_str().unwrap());
    let items = projection["turnItems"].as_array().unwrap();
    let item = items
        .iter()
        .find(|item| item["type"] == "user_input_request" && item["requestId"] == request["id"])
        .unwrap();

    let preserved = reason == ProviderSessionReleaseReason::ServerShutdown;
    let expected = |kept, ended| if preserved { kept } else { ended };
    assert_eq!(request["status"], expected("pending", "cancelled"));
    assert_eq!(
        request["responseCapability"]["type"],
        expected("live", "not_resumable")
    );
    assert_eq!(node["status"], expected("waiting", "cancelled"));
    assert_eq!(item["status"], expected("waiting", "cancelled"));
}

#[tokio::test]
async fn preserves_questions_only_for_server_shutdown_manual_shutdown() {
    preserves_questions_only_for_server_shutdown(ProviderSessionReleaseReason::ManualShutdown)
        .await;
}

#[tokio::test]
async fn preserves_questions_only_for_server_shutdown_server_shutdown() {
    preserves_questions_only_for_server_shutdown(ProviderSessionReleaseReason::ServerShutdown)
        .await;
}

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
    // Only this tells that the agent may still run.
    assert!(world.manager.is_closing_late(&[INSTANCE.to_owned()]));
    assert!(!world.manager.is_closing_late(&["another".to_owned()]));
    // The runtime a caller kept answers, but no longer reaches a provider.
    assert_eq!(runtime.provider_session()["status"], "ready");
}
