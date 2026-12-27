//! What a session has loaded natively, and when it lets a thread go.

use std::sync::OnceLock;
use std::time::Duration;

use futures::StreamExt;
use ortres_provider::adapter_event::ProviderAdapterV2Event;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_id_allocator::{allocate, derive};
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2ResumeThreadInput;

use super::super::test_fixture::*;
use super::*;

type Runtime = Arc<dyn ProviderAdapterV2SessionRuntime>;

/// Offers the provider's event and waits for subscribers to see it, so the manager has handled it.
async fn publish(world: &World, runtime: &Runtime, event: Value) {
    let subscription = runtime.subscribe_events().unwrap().await.unwrap();
    let mut events = subscription.events;
    let expected: ProviderAdapterV2Event = serde_json::from_value(event.clone()).unwrap();
    world.events_of(runtime.provider_session_id()).offer(event);
    let seen = tokio::time::timeout(Duration::from_secs(20), events.next()).await;
    assert_eq!(seen.expect("no event arrived").unwrap().unwrap(), expected);
}

/// Runs a turn of the provider thread to its end.
async fn run_turn(
    world: &World,
    runtime: &Runtime,
    thread_id: &str,
    provider_thread: &Value,
    run_ordinal: u64,
) {
    let turn = world.turn_input(thread_id, provider_thread, run_ordinal);
    runtime.start_turn(turn).await.unwrap();
    // The pump marks the thread idle before subscribers see its terminal.
    let provider_thread_id = provider_thread["id"].as_str().unwrap();
    let terminal = world.turn_terminal(provider_thread_id, run_ordinal);
    publish(world, runtime, terminal).await;
}

async fn take_unload(world: &World) -> String {
    world.provider.unloads.take().await
}

fn resume_input(thread_id: &str, provider_thread: &Value) -> ProviderAdapterV2ResumeThreadInput {
    ProviderAdapterV2ResumeThreadInput {
        provider_thread: provider_thread.clone(),
        thread_id: Some(thread_id.to_owned()),
        model_selection: Some(model_selection()),
        runtime_policy: Some(runtime_policy()),
        imported_native_session: None,
    }
}

#[tokio::test]
async fn resumes_a_thread_natively_again_after_its_start_failed() {
    let world = LayerTest {
        start_turn: Some(hook(|| async {
            Err(ProviderAdapterV2Error::Protocol {
                driver: DRIVER.to_owned(),
                detail: "startTurn failed".to_owned(),
                reason: None,
                payload: None,
                cause: None,
            })
        })),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-failed-start-resume";
    let session = world.create_thread(thread_id).await;
    let runtime = world.open(thread_id, &session).await;
    let provider_thread =
        world.provider_thread(thread_id, &session, &format!("native-{thread_id}"));
    let resume = || runtime.resume_thread(resume_input(thread_id, &provider_thread));
    resume().await.unwrap();
    resume().await.unwrap();
    assert_eq!(world.provider.state().resume_count, 1);
    let turn = world.turn_input(thread_id, &provider_thread, 1);
    runtime.start_turn(turn).await.unwrap_err();
    resume().await.unwrap();
    assert_eq!(world.provider.state().resume_count, 2);
}

/// A thread with a session of its own unless one is given, resumed twice.
struct Cached {
    thread_id: String,
    runtime: Runtime,
    provider_thread: Value,
}

impl Cached {
    async fn resume(&self) {
        let input = resume_input(&self.thread_id, &self.provider_thread);
        self.runtime.resume_thread(input).await.unwrap();
    }
}

async fn open_cached_runtime(world: &World, thread_id: &str, shared: Option<&str>) -> Cached {
    let own = world.create_thread(thread_id).await;
    let session = shared.map_or(own, str::to_owned);
    let cached = Cached {
        thread_id: thread_id.to_owned(),
        runtime: world.open(thread_id, &session).await,
        provider_thread: world.provider_thread(thread_id, &session, thread_id),
    };
    cached.resume().await;
    cached.resume().await;
    cached
}

async fn count_raw_resumes(world: &World, cached: &Cached) -> usize {
    let before = world.provider.state().resume_count;
    cached.resume().await;
    world.provider.state().resume_count - before
}

#[tokio::test]
async fn invalidates_only_errored_threads_and_keeps_reusable_session_errors_cached() {
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        ..LayerTest::default()
    }
    .build();
    let failed = open_cached_runtime(&world, "idle-failed-runtime", None).await;
    let healthy = open_cached_runtime(&world, "idle-healthy-runtime", None).await;
    let session = failed.runtime.provider_session_id().to_owned();
    let sibling = open_cached_runtime(&world, "idle-healthy-sibling", Some(&session)).await;
    assert!(Arc::ptr_eq(&sibling.runtime, &failed.runtime));
    assert_eq!(world.provider.state().open_count, 2);
    assert_eq!(world.provider.state().resume_count, 3);

    let thread_updated = |provider_thread: &Value| {
        json!({
            "type": "provider_thread.updated",
            "driver": DRIVER,
            "providerThread": provider_thread,
        })
    };
    let runtime = &failed.runtime;
    publish(&world, runtime, thread_updated(&failed.provider_thread)).await;
    let mut session_error = world.session_updated(runtime, "error");
    session_error["providerSession"]["lastError"] = json!("Reusable turn failure");
    publish(&world, runtime, session_error).await;
    let reusable_thread = count_raw_resumes(&world, &failed).await;
    let sibling_thread = count_raw_resumes(&world, &sibling).await;
    assert_eq!((reusable_thread, sibling_thread), (0, 0));

    let mut errored = failed.provider_thread.clone();
    errored["status"] = json!("error");
    publish(&world, runtime, thread_updated(&errored)).await;
    let healthy_runtime = count_raw_resumes(&world, &healthy).await;
    let sibling_thread = count_raw_resumes(&world, &sibling).await;
    let failed_thread = count_raw_resumes(&world, &failed).await;
    let failed_thread_again = count_raw_resumes(&world, &failed).await;
    assert_eq!(
        (
            healthy_runtime,
            sibling_thread,
            failed_thread,
            failed_thread_again
        ),
        (0, 0, 1, 0)
    );
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Archive {
    Succeeds,
    Fails,
    Hangs,
}

async fn archives_an_idle_delegated_child(kept_open: bool, archive: Archive) {
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        archive: match archive {
            Archive::Succeeds => None,
            Archive::Fails => Some(hook(|| async {
                Err(ProviderAdapterV2Error::Protocol {
                    driver: DRIVER.to_owned(),
                    detail: "archive refused".to_owned(),
                    reason: None,
                    payload: None,
                    cause: None,
                })
            })),
            Archive::Hangs => Some(hook(std::future::pending)),
        },
        // Another thread's work keeps the shared session open past the children's idle unloads.
        has_pending_background_work: Some(hook(move || async move { kept_open })),
        ..LayerTest::default()
    }
    .build();
    let parent_thread_id = "thread-provider-session-manager-archive-parent";
    let parent_run_id = derive::run(parent_thread_id, 1);
    let session = derive::provider_session(INSTANCE);
    world.create_thread(parent_thread_id).await;
    let mut deliver_pending = None;
    for delivery in ["pending", "delivered"] {
        let thread_id = format!("thread-provider-session-manager-archive-{delivery}");
        let run_id = derive::run(&thread_id, 1);
        let task_id = derive::root_node(&run_id);
        let provider_thread =
            world.provider_thread(&thread_id, &session, &format!("native-{delivery}"));
        let mut created = world.thread_created(
            &thread_id,
            &ThreadCreated {
                delegated_by: Some(parent_thread_id),
                ..ThreadCreated::default()
            },
        );
        created["payload"]["forkedFrom"] = json!({ "type": "node", "nodeId": task_id });
        let task_event = |state: &str| {
            let now = world.now();
            json!({
                "id": allocate::event(allocate::EventInput {
                    thread_id: Some(parent_thread_id),
                    ..allocate::EventInput::default()
                }),
                "type": "subagent.updated",
                "threadId": parent_thread_id,
                "nodeId": task_id,
                "providerInstanceId": INSTANCE,
                "occurredAt": now,
                "payload": {
                    "id": task_id,
                    "threadId": parent_thread_id,
                    "runId": parent_run_id,
                    "parentNodeId": derive::root_node(&parent_run_id),
                    "origin": "app_owned",
                    "createdBy": "agent",
                    "driver": DRIVER,
                    "providerInstanceId": INSTANCE,
                    "providerThreadId": null,
                    "childThreadId": thread_id,
                    "nativeTaskRef": null,
                    "prompt": "Delegated work",
                    "title": null,
                    "model": null,
                    "completionDelivery": { "state": state, "observedByRunId": null },
                    "status": "completed",
                    "result": "Done.",
                    "startedAt": now,
                    "completedAt": now,
                    "updatedAt": now,
                },
            })
        };
        if delivery == "pending" {
            deliver_pending = Some(task_event("delivered"));
        }
        world.write(vec![created, task_event(delivery)]).await;
        let runtime = world.open(&thread_id, &session).await;
        run_turn(&world, &runtime, &thread_id, &provider_thread, 1).await;
    }

    world.clock.adjust(1_000).await;
    assert_eq!(take_unload(&world).await, "archive:native-delivered");
    if archive != Archive::Succeeds {
        if archive == Archive::Hangs {
            world.clock.adjust(10_000).await;
        }
        // An archive that never finished may have left the thread loaded.
        assert_eq!(take_unload(&world).await, "unload:native-delivered");
        return;
    }
    // The pending child stays loaded, and keeps the session open, until its parent takes the
    // result.
    world.write(vec![deliver_pending.unwrap()]).await;
    world.clock.adjust(1_000).await;
    assert_eq!(take_unload(&world).await, "archive:native-pending");
    if !kept_open {
        assert_eq!(take_unload(&world).await, "close");
    }
}

#[tokio::test]
async fn archives_an_idle_delegated_child_once_its_parent_has_the_result_kept_open_succeeds() {
    archives_an_idle_delegated_child(true, Archive::Succeeds).await;
}

#[tokio::test]
async fn archives_an_idle_delegated_child_once_its_parent_has_the_result_closed_succeeds() {
    archives_an_idle_delegated_child(false, Archive::Succeeds).await;
}

#[tokio::test]
async fn archives_an_idle_delegated_child_once_its_parent_has_the_result_closed_fails() {
    archives_an_idle_delegated_child(false, Archive::Fails).await;
}

#[tokio::test]
async fn archives_an_idle_delegated_child_once_its_parent_has_the_result_closed_hangs() {
    archives_an_idle_delegated_child(false, Archive::Hangs).await;
}

#[tokio::test]
async fn unloads_each_idle_native_thread_a_fresh_session_replaced_in_the_same_app_thread() {
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        // Keep the shared app-server open, as other conversations do.
        has_pending_background_work: Some(hook(|| async { true })),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-fresh-rounds";
    world.create_thread(thread_id).await;
    let session = derive::provider_session(INSTANCE);
    let runtime = world.open(thread_id, &session).await;
    // Each scheduled "fresh session" round opens a new native thread in the same app thread.
    for round in [1, 2] {
        let native_id = format!("native-round-{round}");
        let provider_thread = world.provider_thread(thread_id, &session, &native_id);
        run_turn(&world, &runtime, thread_id, &provider_thread, round).await;
    }

    world.clock.adjust(1_000).await;
    let mut unloaded = world.provider.state().unloaded_native_thread_ids;
    unloaded.sort();
    assert_eq!(unloaded, ["native-round-1", "native-round-2"]);
}

#[tokio::test]
async fn re_attaching_a_thread_waits_for_its_in_flight_unload_then_reloads_it() {
    let unload_started = Latch::default();
    let release_unload = Latch::default();
    let provider = Arc::new(OnceLock::<Arc<FakeProvider>>::new());
    let resumes_before_unload = Arc::new(OnceLock::new());
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        before_unload: Some(hook({
            let (started, release) = (unload_started.clone(), release_unload.clone());
            let provider = Arc::clone(&provider);
            let resumes = Arc::clone(&resumes_before_unload);
            move || {
                started.open();
                let released = release.wait();
                let (provider, resumes) = (Arc::clone(&provider), Arc::clone(&resumes));
                async move {
                    released.await;
                    let provider = provider.get().unwrap();
                    let _ = resumes.set(provider.state().resume_count);
                }
            }
        })),
        ..LayerTest::default()
    }
    .build();
    let _ = provider.set(Arc::clone(&world.provider));
    let thread_id = "thread-provider-session-manager-unload-race-a";
    let other_thread_id = "thread-provider-session-manager-unload-race-b";
    let session = derive::provider_session(INSTANCE);
    let provider_thread = world.provider_thread(thread_id, &session, "native-thread");
    let mut stored = world.event(
        "provider-thread.updated",
        thread_id,
        provider_thread.clone(),
    );
    stored["driver"] = json!(DRIVER);
    world
        .write(vec![
            world.thread_created(thread_id, &ThreadCreated::default()),
            world.thread_created(other_thread_id, &ThreadCreated::default()),
            stored,
        ])
        .await;
    let runtime = world.open(thread_id, &session).await;
    world.open(other_thread_id, &session).await;
    let resume = || runtime.resume_thread(resume_input(thread_id, &provider_thread));
    resume().await.unwrap();

    let detach = tokio::spawn(world.manager.detach(DetachProviderSessionInput {
        provider_session_id: session.clone(),
        thread_id: thread_id.to_owned(),
        detail: None,
        revoke_mcp_credential: None,
    }));
    unload_started.wait().await;
    let reattach = tokio::spawn(resume());
    settle().await;
    release_unload.open();
    detach.await.unwrap().unwrap();
    reattach.await.unwrap().unwrap();

    assert_eq!(resumes_before_unload.get(), Some(&1));
    assert_eq!(world.provider.state().resume_count, 2);
    assert_eq!(
        world.provider.state().unloaded_native_thread_ids,
        ["native-thread"]
    );
    assert!(world.get(&session).await.is_some());
}
