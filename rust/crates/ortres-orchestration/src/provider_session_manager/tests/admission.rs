//! Room for one more harness process: the cap, the host's memory and eviction.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use tokio::task::JoinHandle;

use super::super::test_fixture::*;
use super::*;
use crate::session_admission::HostMemory;
use ortres_provider::provider_core::server_id_allocator::allocate;

const GIB: i64 = 1024 * 1024 * 1024;
const TEN_MINUTES_MS: i64 = 10 * 60 * 1000;

type Opening = JoinHandle<ProviderSessionManagerV2Result<Arc<dyn ProviderAdapterV2SessionRuntime>>>;

struct Thread {
    thread_id: String,
    provider_session_id: String,
}

async fn open_admission_threads<const COUNT: usize>(world: &World, name: &str) -> [Thread; COUNT] {
    let thread_ids: [String; COUNT] =
        std::array::from_fn(|index| format!("thread-admission-{name}-{index}"));
    let created = thread_ids
        .iter()
        .map(|id| world.thread_created(id, &ThreadCreated::default()))
        .collect();
    world.write(created).await;
    thread_ids.map(|thread_id| Thread {
        provider_session_id: allocate::provider_session(INSTANCE, &thread_id),
        thread_id,
    })
}

fn input(world: &World, thread: &Thread) -> OpenProviderSessionInput {
    world.open_input(&thread.thread_id, &thread.provider_session_id)
}

fn input_in(world: &World, thread: &Thread, cwd: String) -> OpenProviderSessionInput {
    let mut input = input(world, thread);
    input.runtime_policy.cwd = Some(cwd);
    input
}

fn tmpdir() -> String {
    std::env::temp_dir().to_str().unwrap().to_owned()
}

async fn open(world: &World, thread: &Thread) {
    world
        .open(&thread.thread_id, &thread.provider_session_id)
        .await;
}

fn opening(world: &World, input: OpenProviderSessionInput) -> Opening {
    tokio::spawn(world.manager.open(input))
}

/// An open that opens the latch when it has to wait for room.
fn waiting_open(world: &World, mut input: OpenProviderSessionInput) -> (Opening, Latch) {
    let waiting = Latch::default();
    let reached = waiting.clone();
    input.on_waiting_for_capacity = Some(Box::new(move || {
        reached.open();
        Box::pin(async {})
    }));
    (opening(world, input), waiting)
}

/// Fails instead of hanging when the open never gets its room.
async fn joined(opening: Opening) {
    let opened = tokio::time::timeout(Duration::from_secs(20), opening).await;
    opened.expect("the open kept waiting").unwrap().unwrap();
}

fn is_live(world: &World, thread: &Thread) -> bool {
    world.manager.is_live(&thread.provider_session_id)
}

fn memory(available_memory_bytes: i64, total_memory_bytes: i64) -> HostMemory {
    HostMemory {
        available_memory_bytes,
        total_memory_bytes,
    }
}

async fn start_turn(
    world: &World,
    runtime: &Arc<dyn ProviderAdapterV2SessionRuntime>,
    thread: &Thread,
) {
    let provider_thread = world.provider_thread(
        &thread.thread_id,
        &thread.provider_session_id,
        "native-thread",
    );
    let turn = world.turn_input(&thread.thread_id, &provider_thread, 1);
    runtime.start_turn(turn).await.unwrap();
}

#[tokio::test]
async fn queues_an_open_at_the_process_cap_instead_of_spawning() {
    let world = LayerTest {
        max_live_sessions: Some(1),
        ..LayerTest::default()
    }
    .build();
    let [first, second] = open_admission_threads(&world, "cap").await;
    let runtime = world
        .open(&first.thread_id, &first.provider_session_id)
        .await;
    // A turn in flight keeps the first process from being evicted.
    start_turn(&world, &runtime, &first).await;
    let (opening, waiting) = waiting_open(&world, input(&world, &second));
    waiting.wait().await;
    assert_eq!(world.provider.state().open_count, 1);
    assert!(!is_live(&world, &second));

    world.close(&first.provider_session_id).await.unwrap();
    joined(opening).await;
    assert_eq!(world.provider.state().open_count, 2);
    assert!(is_live(&world, &second));
}

#[tokio::test]
async fn charges_a_second_session_in_a_folder_the_shared_process_already_holds() {
    let world = LayerTest {
        max_live_sessions: Some(1),
        shared_process_key: Some("kilo:shared"),
        ..LayerTest::default()
    }
    .build();
    let [first, second] = open_admission_threads(&world, "shared-folder").await;
    open(&world, &first).await;

    // The pool refuses a second session in a held folder, so this open starts a process and the
    // cap must stop it.
    let (opening, waiting) = waiting_open(&world, input(&world, &second));
    waiting.wait().await;
    assert_eq!(world.provider.state().open_count, 1);
    assert!(!is_live(&world, &second));

    world.close(&first.provider_session_id).await.unwrap();
    joined(opening).await;
    assert_eq!(world.provider.state().open_count, 2);
    assert!(is_live(&world, &second));
}

#[tokio::test]
async fn admits_a_new_folder_into_a_shared_process_for_free() {
    let host = FakeHostResources::new(memory(GIB, 16 * GIB));
    let world = LayerTest {
        host_memory: Some(host),
        has_pending_background_work: Some(hook(|| async { true })),
        shared_process_key: Some("kilo:shared"),
        ..LayerTest::default()
    }
    .build();
    let [first, second] = open_admission_threads(&world, "join-folder").await;
    open(&world, &first).await;
    // Let admission sample the tight host memory.
    world.clock.adjust(5_000).await;

    let second_opening = opening(&world, input_in(&world, &second, tmpdir()));
    joined(second_opening).await;
    assert!(is_live(&world, &second));
    assert_eq!(world.provider.state().open_count, 2);
}

#[tokio::test]
async fn reserves_one_process_for_a_burst_of_cold_shared_opens() {
    let started = Queue::default();
    let release = Latch::default();
    let world = LayerTest {
        max_live_sessions: Some(1),
        before_open: Some(before_open({
            let (started, release) = (started.clone(), release.clone());
            move |_| {
                started.offer(());
                release.wait()
            }
        })),
        shared_process_key: Some("kilo:shared"),
        ..LayerTest::default()
    }
    .build();
    let [first, second] = open_admission_threads(&world, "burst").await;
    let first_opening = opening(&world, input(&world, &first));
    started.take().await;
    let second_opening = opening(&world, input_in(&world, &second, tmpdir()));
    // At the cap, the second open may only proceed because it reserves no second process.
    started.take().await;

    release.open();
    joined(first_opening).await;
    joined(second_opening).await;
    assert_eq!(world.provider.state().open_count, 2);
}

#[tokio::test]
async fn evicts_an_idle_process_to_admit_a_new_one() {
    let world = LayerTest {
        max_live_sessions: Some(1),
        ..LayerTest::default()
    }
    .build();
    let [first, second] = open_admission_threads(&world, "evict").await;
    open(&world, &first).await;
    // A session just opened is about to start its turn: the next open waits instead of closing it.
    let (opening, waiting) = waiting_open(&world, input(&world, &second));
    waiting.wait().await;
    assert!(is_live(&world, &first));
    assert_eq!(world.provider.state().close_count, 0);

    world.clock.adjust(75_000).await;
    joined(opening).await;
    assert!(!is_live(&world, &first));
    assert!(is_live(&world, &second));
    assert_eq!(world.provider.state().close_count, 1);
}

#[tokio::test]
async fn waits_for_free_memory_before_starting_another_harness() {
    let host = FakeHostResources::new(memory(GIB, 16 * GIB));
    let world = LayerTest {
        host_memory: Some(Arc::clone(&host)),
        has_pending_background_work: Some(hook(|| async { true })),
        ..LayerTest::default()
    }
    .build();
    let [first, second] = open_admission_threads(&world, "memory").await;
    // The first harness always starts, even on a full machine.
    open(&world, &first).await;
    // Host memory is sampled in the background while a harness runs.
    world.clock.adjust(5_000).await;
    let (opening, waiting) = waiting_open(&world, input(&world, &second));
    waiting.wait().await;
    assert_eq!(world.provider.state().open_count, 1);
    assert_eq!(world.provider.state().close_count, 0);

    host.set(memory(8 * GIB, 16 * GIB));
    // The next sample and the waiter's recheck both land within this window.
    world.clock.adjust(30_000).await;
    joined(opening).await;
    assert_eq!(world.provider.state().open_count, 2);
}

#[tokio::test]
async fn takes_a_reading_for_a_cold_burst_of_opens_673() {
    // Floor 1.12 GiB on a 16 GiB host, 0.5 GiB per process: three opens fit, the fourth does not.
    let host = FakeHostResources::new(memory(3 * GIB, 16 * GIB));
    let gate = Latch::default();
    let reached = Arc::new(AtomicUsize::new(0));
    let three_reached = Latch::default();
    let waiting_count = Arc::new(AtomicUsize::new(0));
    let all_waiting = Latch::default();
    let world = LayerTest {
        host_memory: Some(Arc::clone(&host)),
        before_open: Some(before_open({
            let (reached, three) = (Arc::clone(&reached), three_reached.clone());
            let gate = gate.clone();
            move |_| {
                if reached.fetch_add(1, Ordering::SeqCst) + 1 == 3 {
                    three.open();
                }
                gate.wait()
            }
        })),
        ..LayerTest::default()
    }
    .build();
    let threads: [Thread; 10] = open_admission_threads(&world, "burst").await;
    let openings: Vec<Opening> = threads
        .iter()
        .map(|thread| {
            let mut input = input(&world, thread);
            let (count, all) = (Arc::clone(&waiting_count), all_waiting.clone());
            input.on_waiting_for_capacity = Some(Box::new(move || {
                if count.fetch_add(1, Ordering::SeqCst) + 1 == 7 {
                    all.open();
                }
                Box::pin(async {})
            }));
            opening(&world, input)
        })
        .collect();
    // Every open past the third waits, decided from a reading taken for the burst.
    all_waiting.wait().await;
    // Exactly three reached the provider; the rest were held back by the reading.
    three_reached.wait().await;
    assert_eq!(reached.load(Ordering::SeqCst), 3);
    assert_eq!(world.provider.state().open_count, 0);
    assert_eq!(world.provider.state().close_count, 0);

    gate.open();
    host.set(memory(16 * GIB, 16 * GIB));
    world.clock.adjust(60_000).await;
    for opening in openings {
        joined(opening).await;
    }
    assert_eq!(world.provider.state().open_count, 10);
}

#[tokio::test]
async fn releases_one_idle_process_per_reading_673() {
    let host = FakeHostResources::new(memory(3 * GIB, 4 * GIB));
    let world = LayerTest {
        host_memory: Some(Arc::clone(&host)),
        ..LayerTest::default()
    }
    .build();
    let [first, second, third] = open_admission_threads(&world, "one-release").await;
    open(&world, &first).await;
    open(&world, &second).await;
    // Both are idle past the eviction grace.
    world.clock.adjust(75_000).await;
    // Below the floor for another 0.5 GiB process, above the pressure level, so the wait itself is
    // what releases an idle process.
    host.set(memory(7 * GIB / 10, 4 * GIB));
    // Let the sampler record that reading; the release decision then starts from it.
    world.clock.adjust(5_000).await;

    joined(opening(&world, input(&world, &third))).await;
    // The release's estimate covers the new process; a second release would decide on the same
    // stale reading and free what the reading already counted as gone.
    assert_eq!(world.provider.state().close_count, 1);
    assert_eq!(world.provider.state().open_count, 3);
    assert!(!is_live(&world, &first));
    assert!(is_live(&world, &third));
}

#[tokio::test]
async fn releases_idle_sessions_right_away_under_memory_pressure() {
    let host = FakeHostResources::new(memory(8 * GIB, 16 * GIB));
    let world = LayerTest {
        host_memory: Some(Arc::clone(&host)),
        ..LayerTest::default()
    }
    .build();
    let [first] = open_admission_threads(&world, "pressure").await;
    open(&world, &first).await;
    world.clock.adjust(15_000).await;
    assert!(is_live(&world, &first));

    host.set(memory(GIB, 16 * GIB));
    world.clock.adjust(15_000).await;
    // Still inside the grace after its open.
    assert!(is_live(&world, &first));
    world.clock.adjust(45_000).await;
    assert!(!is_live(&world, &first));
}

#[tokio::test]
async fn keeps_a_session_that_becomes_busy_while_its_eviction_is_probed() {
    let probe_started = Latch::default();
    let resume_probe = Latch::default();
    let world = LayerTest {
        max_live_sessions: Some(1),
        idle_timeout_ms: Some(TEN_MINUTES_MS),
        has_pending_background_work: Some(hook({
            let (started, resume) = (probe_started.clone(), resume_probe.clone());
            move || {
                started.open();
                let resumed = resume.wait();
                async move {
                    resumed.await;
                    false
                }
            }
        })),
        ..LayerTest::default()
    }
    .build();
    let [first, second] = open_admission_threads(&world, "busy").await;
    let runtime = world
        .open(&first.thread_id, &first.provider_session_id)
        .await;
    world.clock.adjust(75_000).await;

    let (opening, _) = waiting_open(&world, input(&world, &second));
    // The eviction snapshot has this session idle and is probing it for background work.
    probe_started.wait().await;
    // Its turn starts after the snapshot was taken, while the probe is still yielding.
    start_turn(&world, &runtime, &first).await;
    resume_probe.open();
    world.clock.adjust(1_000).await;

    assert!(is_live(&world, &first));
    assert!(!is_live(&world, &second));
    assert_eq!(world.provider.state().close_count, 0);

    world.close(&first.provider_session_id).await.unwrap();
    joined(opening).await;
    assert!(is_live(&world, &second));
}

#[tokio::test]
async fn keeps_a_session_with_pending_background_work_at_the_cap() {
    let pending = Arc::new(AtomicBool::new(true));
    let world = LayerTest {
        max_live_sessions: Some(1),
        idle_timeout_ms: Some(TEN_MINUTES_MS),
        has_pending_background_work: Some(hook({
            let pending = Arc::clone(&pending);
            move || {
                let pending = pending.load(Ordering::SeqCst);
                async move { pending }
            }
        })),
        ..LayerTest::default()
    }
    .build();
    let [first, second] = open_admission_threads(&world, "background").await;
    open(&world, &first).await;
    world.clock.adjust(75_000).await;

    let (opening, waiting) = waiting_open(&world, input(&world, &second));
    waiting.wait().await;
    assert!(is_live(&world, &first));
    assert!(!is_live(&world, &second));
    assert_eq!(world.provider.state().close_count, 0);

    // Its background task ends; the next capacity recheck evicts it and admits the new session.
    pending.store(false, Ordering::SeqCst);
    world.clock.adjust(15_000).await;
    joined(opening).await;
    assert!(!is_live(&world, &first));
    assert!(is_live(&world, &second));
    assert_eq!(world.provider.state().close_count, 1);
}

#[tokio::test]
async fn evicts_the_least_recently_active_session_at_the_cap() {
    let world = LayerTest {
        max_live_sessions: Some(2),
        idle_timeout_ms: Some(TEN_MINUTES_MS),
        ..LayerTest::default()
    }
    .build();
    let [first, second, third] = open_admission_threads(&world, "activity").await;
    open(&world, &first).await;
    world.clock.adjust(40_000).await;
    open(&world, &second).await;
    // Both have been idle past the eviction grace, but the first session was used more recently.
    world.clock.adjust(110_000).await;
    open(&world, &first).await;

    joined(opening(&world, input(&world, &third))).await;
    assert!(is_live(&world, &first));
    assert!(!is_live(&world, &second));
    assert!(is_live(&world, &third));
    assert_eq!(world.provider.state().close_count, 1);
}

/// The clock does not move, so only the signal of the close can end the wait.
#[tokio::test]
async fn keeps_a_capacity_signal_sent_before_the_wait_starts() {
    let world = LayerTest {
        max_live_sessions: Some(1),
        ..LayerTest::default()
    }
    .build();
    let [first, second] = open_admission_threads(&world, "signal").await;
    open(&world, &first).await;
    let mut input = input(&world, &second);
    let closing = Mutex::new(world.close(&first.provider_session_id));
    input.on_waiting_for_capacity = Some(Box::new(move || {
        Box::pin(async move { closing.into_inner().unwrap().await.unwrap() })
    }));
    joined(opening(&world, input)).await;
}

#[tokio::test]
async fn gives_back_the_room_of_an_open_whose_caller_goes_away() {
    let opens = Arc::new(AtomicUsize::new(0));
    let reached = Latch::default();
    let world = LayerTest {
        max_live_sessions: Some(1),
        before_open: Some(before_open({
            let (opens, reached) = (Arc::clone(&opens), reached.clone());
            move |_| {
                let first = opens.fetch_add(1, Ordering::SeqCst) == 0;
                reached.open();
                async move {
                    if first {
                        std::future::pending::<()>().await;
                    }
                }
            }
        })),
        ..LayerTest::default()
    }
    .build();
    let [first, second, third] = open_admission_threads(&world, "abandoned").await;
    let admitted = opening(&world, input(&world, &first));
    reached.wait().await;
    let (queued, waiting) = waiting_open(&world, input(&world, &second));
    waiting.wait().await;

    queued.abort();
    admitted.abort();
    settle().await;
    joined(opening(&world, input(&world, &third))).await;
    assert_eq!(world.provider.state().open_count, 1);
    assert!(!is_live(&world, &second));
}

#[tokio::test]
async fn releases_no_second_process_on_a_reading_one_release_was_not_enough_for() {
    let host = FakeHostResources::new(memory(3 * GIB, 4 * GIB));
    let world = LayerTest {
        host_memory: Some(Arc::clone(&host)),
        ..LayerTest::default()
    }
    .build();
    let [first, second, third, fourth] = open_admission_threads(&world, "not-enough").await;
    open(&world, &first).await;
    open(&world, &second).await;
    world.clock.adjust(75_000).await;
    // Its 0.5 GiB stays reserved for 10 s, so one release does not cover the next open.
    open(&world, &third).await;
    host.set(memory(7 * GIB / 10, 4 * GIB));
    world.clock.adjust(5_000).await;

    let (opening, waiting) = waiting_open(&world, input(&world, &fourth));
    waiting.wait().await;
    assert_eq!(world.provider.state().close_count, 1);
    assert!(is_live(&world, &second));
    opening.abort();
}
