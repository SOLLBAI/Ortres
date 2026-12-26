//! The events of a session, and how its subscribers learn of its end.

use futures::StreamExt;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;

use super::super::test_fixture::*;
use super::*;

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
