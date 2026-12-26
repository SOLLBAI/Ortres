//! Opening sessions, and what stops an open.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use ortres_provider::adapter_event::OrchestrationV2ProviderFailureClass;
use ortres_provider::provider_failure_text::{ProviderFailureInput, make_provider_failure};

use super::super::test_fixture::*;
use super::*;

fn assert_same(
    left: &Arc<dyn ProviderAdapterV2SessionRuntime>,
    right: &Arc<dyn ProviderAdapterV2SessionRuntime>,
) {
    assert!(Arc::ptr_eq(left, right));
}

#[tokio::test]
async fn opens_independent_sessions_concurrently() {
    let started = Queue::default();
    let release_opens = Latch::default();
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        before_open: Some(before_open({
            let (started, release_opens) = (started.clone(), release_opens.clone());
            move |_| {
                started.offer(());
                release_opens.wait()
            }
        })),
        ..LayerTest::default()
    }
    .build();
    let first_thread = "thread-provider-session-manager-concurrent-a";
    let second_thread = "thread-provider-session-manager-concurrent-b";
    let first_session = world.create_thread(first_thread).await;
    let second_session = world.create_thread(second_thread).await;
    let first = tokio::spawn(world.opening(first_thread, &first_session));
    started.take().await;
    let second = tokio::spawn(world.opening(second_thread, &second_session));
    started.take().await;
    release_opens.open();
    let first = first.await.unwrap().unwrap();
    let second = second.await.unwrap().unwrap();
    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(world.provider.state().open_count, 2);
}

#[tokio::test]
async fn opens_a_duplicate_session_only_once() {
    let started = Arc::new(AtomicUsize::new(0));
    let first_open_started = Latch::default();
    let release_open = Latch::default();
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        before_open: Some(before_open({
            let started = Arc::clone(&started);
            let (first, release) = (first_open_started.clone(), release_open.clone());
            move |_| {
                started.fetch_add(1, Ordering::SeqCst);
                first.open();
                release.wait()
            }
        })),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-single-flight";
    let session = world.create_thread(thread_id).await;
    let first = tokio::spawn(world.opening(thread_id, &session));
    first_open_started.wait().await;
    let second = tokio::spawn(world.opening(thread_id, &session));
    settle().await;
    assert_eq!(started.load(Ordering::SeqCst), 1);
    release_open.open();
    let first = first.await.unwrap().unwrap();
    assert_same(&first, &second.await.unwrap().unwrap());
    assert_eq!(world.provider.state().open_count, 1);
}

#[tokio::test]
async fn stops_a_session_still_opening_when_its_layer_shuts_down() {
    let handshake_started = Latch::default();
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        spawn_before_open: true,
        before_open: Some(before_open({
            let handshake_started = handshake_started.clone();
            move |_| {
                handshake_started.open();
                std::future::pending()
            }
        })),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-shutdown-during-open";
    let session = world.create_thread(thread_id).await;
    let opening = tokio::spawn(world.opening(thread_id, &session));
    handshake_started.wait().await;
    assert_eq!(world.provider.state().close_count, 0);
    world.manager.close_layer().await;
    assert_eq!(world.provider.state().close_count, 1);
    let Err(error) = opening.await.unwrap() else {
        panic!("the open was interrupted");
    };
    assert_eq!(error.tag(), "ProviderSessionOpenError");
}

struct TempFolder(PathBuf);

impl TempFolder {
    fn new(name: &str) -> Self {
        let id = std::process::id();
        let folder = std::env::temp_dir().join(format!("ortres-session-manager-{name}-{id}"));
        std::fs::create_dir_all(&folder).unwrap();
        Self(folder)
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn rejects_a_workspace_before_opening_a_provider_session(state: &str) {
    let root = TempFolder::new(state);
    let cwd = root.0.join("workspace");
    if state == "file" {
        std::fs::write(&cwd, "not a directory").unwrap();
    }
    let cwd = cwd.to_str().unwrap().to_owned();
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        host_file_system: true,
        ..LayerTest::default()
    }
    .build();
    let thread_id = format!("thread-{state}-workspace");
    let session = world.create_thread(&thread_id).await;
    let mut input = world.open_input(&thread_id, &session);
    input.runtime_policy.cwd = Some(cwd.clone());
    let Err(error) = world.manager.open(input).await else {
        panic!("the workspace is not a folder");
    };
    assert_eq!(error.tag(), "ProviderWorkspaceMissingError");
    let message = error.to_string();
    assert!(message.contains(&cwd), "{message}");
    assert!(message.contains("Restore the folder at this path before retrying."));
    // The chat offers to relink or recreate the folder on this code.
    let failure = make_provider_failure(&ProviderFailureInput {
        cause: Some(&error.to_cause().0),
        class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
        ..ProviderFailureInput::default()
    });
    assert_eq!(
        failure.code.as_deref(),
        Some(ORCHESTRATION_V2_WORKSPACE_MISSING_FAILURE_CODE)
    );
    assert_eq!(world.provider.state().open_count, 0);
    assert!(world.get(&session).await.is_none());
    assert_eq!(
        world.projection(&thread_id).await["providerSessions"],
        json!([])
    );
}

#[tokio::test]
async fn rejects_a_missing_workspace_before_opening_a_provider_session() {
    rejects_a_workspace_before_opening_a_provider_session("missing").await;
}

#[tokio::test]
async fn rejects_a_file_workspace_before_opening_a_provider_session() {
    rejects_a_workspace_before_opening_a_provider_session("file").await;
}

/// The rest checks what the TypeScript suite leaves to Effect.
#[tokio::test]
async fn an_open_whose_caller_goes_away_ends_the_process_and_lets_the_next_one_start() {
    let handshakes = Queue::default();
    let hold = Arc::new(AtomicUsize::new(1));
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        spawn_before_open: true,
        before_open: Some(before_open({
            let (handshakes, hold) = (handshakes.clone(), Arc::clone(&hold));
            move |_| {
                handshakes.offer(());
                let holds = hold.swap(0, Ordering::SeqCst) == 1;
                async move {
                    if holds {
                        std::future::pending::<()>().await;
                    }
                }
            }
        })),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread("thread-1").await;
    let first = tokio::spawn(world.opening("thread-1", &session));
    handshakes.take().await;
    let second = tokio::spawn(world.opening("thread-1", &session));
    settle().await;
    first.abort();
    let runtime = second.await.unwrap().unwrap();
    let state = world.provider.state();
    assert_eq!((state.open_count, state.close_count), (1, 1));
    assert_same(&runtime, &world.get(&session).await.unwrap());
}

#[tokio::test]
async fn a_close_while_the_session_opens_leaves_the_opened_one_alone() {
    let (started, release_open) = (Latch::default(), Latch::default());
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        before_open: Some(before_open({
            let (started, release_open) = (started.clone(), release_open.clone());
            move |_| {
                started.open();
                release_open.wait()
            }
        })),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread("thread-1").await;
    let opening = tokio::spawn(world.opening("thread-1", &session));
    started.wait().await;
    world.close(&session).await.unwrap();
    release_open.open();
    opening.await.unwrap().unwrap();
    assert!(world.manager.is_live(&session));
    assert_eq!(world.provider.state().close_count, 0);
}

#[tokio::test]
async fn a_session_released_while_its_attachment_is_stored_stays_released() {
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
    world.close(&session).await.unwrap();
    assert_eq!(world.provider.state().close_count, 1);
    // The interrupted open finds nothing left to release.
    opening.abort();
    world.manager.manager.owned.settled().await;
    assert_eq!(world.provider.state().close_count, 1);
    assert!(!world.manager.is_live(&session));
}
