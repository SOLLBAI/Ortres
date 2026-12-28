use std::sync::atomic::{AtomicI64, Ordering};

use futures::stream;
use ortres_shared::server_settings::ServerSettings;
use ortres_store::payload_scalars::format_iso_millis;
use pretty_assertions::assert_eq;
use tokio::sync::Notify;

use super::*;
use crate::orchestrator::OrchestratorV2DispatchResult;
use crate::provider_commit_batch::BoxError;
use crate::thread_management_service::ThreadManagementFailure;

const HOUR_MS: i64 = 60 * 60 * 1000;

fn millis(iso: &str) -> i64 {
    date_parse(iso).expect("a date")
}

fn now_ms() -> i64 {
    millis("2026-10-19T12:00:00.000Z")
}

fn failed_thread(failed_ago_ms: i64, reset_ago_ms: i64) -> Value {
    let failed_at = format_iso_millis(now_ms() - failed_ago_ms);
    json!({
        "id": "thread:limited",
        "status": "failed",
        "lastErrorClass": "usage_limit",
        "usageLimitResetAt": format_iso_millis(now_ms() - reset_ago_ms),
        "latestRunId": "run:limited",
        "latestRunCompletedAt": failed_at,
        "updatedAt": failed_at,
        "archivedAt": null,
        "settledOverride": null,
        "pendingRuntimeRequest": null,
        "limitRecovery": null,
        "snoozedUntil": null,
    })
}

fn with(mut thread: Value, key: &str, value: Value) -> Value {
    thread[key] = value;
    thread
}

/// A thread whose reset passed an hour ago and whose recovery is armed for it.
fn armed_thread(auto_resume: bool, request_id: Option<&str>) -> Value {
    let mut thread = failed_thread(6 * HOUR_MS, HOUR_MS);
    let mut recovery = json!({
        "runId": "run:limited",
        "resetAt": thread["usageLimitResetAt"],
        "autoResume": auto_resume,
        "snooze": false,
    });
    if let Some(request_id) = request_id {
        recovery["requestId"] = json!(request_id);
    }
    thread["limitRecovery"] = recovery;
    thread
}

fn identity() -> String {
    format!("thread:limited:run:limited:{}", now_ms() - HOUR_MS)
}

#[derive(Default)]
struct World {
    now: AtomicI64,
    candidates: Mutex<Vec<Value>>,
    /// The wake time answered while the clock is before it.
    wake_at: Option<i64>,
    queries: Mutex<Vec<i64>>,
    dispatched: Mutex<Vec<Value>>,
    armed: Mutex<Vec<AutoArmLimitRecovery>>,
    failing_thread: Option<&'static str>,
    /// Holds the first candidate read: (entered, release).
    gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
}

impl World {
    fn fails(&self, thread_id: &str) -> bool {
        self.failing_thread == Some(thread_id)
    }
}

impl LimitRecoveryProjections for World {
    fn get_limit_recovery_candidates(
        &self,
        now_ms: i64,
        _auto_resume: bool,
        _snooze: bool,
    ) -> BoxFuture<'_, Result<Vec<Value>, WriteCause>> {
        Box::pin(async move {
            self.queries.lock().unwrap().push(now_ms);
            let gate = self.gate.lock().unwrap().take();
            if let Some((entered, release)) = gate {
                entered.notify_one();
                release.notified().await;
            }
            Ok(self.candidates.lock().unwrap().clone())
        })
    }

    fn get_limit_recovery_wake_at(
        &self,
        now_ms: i64,
    ) -> BoxFuture<'_, Result<Option<i64>, WriteCause>> {
        Box::pin(async move { Ok(self.wake_at.filter(|wake_at| now_ms < *wake_at)) })
    }
}

impl ThreadDispatch for World {
    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
        Box::pin(async move {
            self.dispatched.lock().unwrap().push(command.clone());
            if self.fails(command["threadId"].as_str().unwrap()) {
                return Err(ThreadManagementFailure::Defect(Arc::new(
                    std::io::Error::other("dispatch broke"),
                )));
            }
            Ok(OrchestratorV2DispatchResult {
                sequence: 1,
                stored_events: Vec::new(),
                replayed: false,
            })
        })
    }
}

impl LimitRecoveryArming for World {
    fn auto_arm_limit_recovery<'a>(
        &'a self,
        input: &'a AutoArmLimitRecovery,
    ) -> BoxFuture<'a, Result<(), OrchestratorError>> {
        Box::pin(async move {
            self.armed.lock().unwrap().push(input.clone());
            if self.fails(&input.thread_id) {
                return Err(OrchestratorError::DomainEventStream { cause: None });
            }
            Ok(())
        })
    }
}

impl RunExecutionServerSettings for World {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        Box::pin(async {
            let settings = json!({
                "autoResumeLimitedThreads": true,
                "snoozeLimitedThreads": false,
            });
            Ok(settings.as_object().unwrap().clone())
        })
    }
}

fn worker(world: &Arc<World>) -> UsageLimitRecoveryWorker {
    let clock = Arc::clone(world);
    UsageLimitRecoveryWorker::new(
        world.clone(),
        world.clone(),
        world.clone(),
        world.clone(),
        Arc::new(move || clock.now.load(Ordering::SeqCst)),
    )
}

fn world_of(candidates: Vec<Value>) -> World {
    World {
        now: AtomicI64::new(now_ms()),
        candidates: Mutex::new(candidates),
        ..World::default()
    }
}

async fn receive(worker: &UsageLimitRecoveryWorker, event: Value) {
    worker
        .listen(stream::iter([Ok(event)]).boxed(), stream::empty().boxed())
        .await;
}

#[tokio::test]
async fn idle_sweeps_skip_sql_until_the_next_wake_time_or_a_relevant_event() {
    let start_ms = millis("2026-07-01T09:00:00.000Z");
    // One armed thread resets at 60s.
    let world = Arc::new(World {
        wake_at: Some(start_ms + 60_000),
        ..World::default()
    });
    let worker = worker(&world);
    for second in (0..=95).step_by(5) {
        world.now.store(start_ms + second * 1000, Ordering::SeqCst);
        worker.sweep().await.unwrap();
        // A streaming item at 60s does not wake it; the failed run at 90s does on the 95s tick.
        if second == 60 {
            let event =
                json!({ "type": "turn-item.updated", "payload": { "type": "assistant_message" } });
            receive(&worker, event).await;
        }
        if second == 90 {
            let event = json!({ "type": "run.updated", "payload": { "status": "failed" } });
            receive(&worker, event).await;
        }
    }
    let queries: Vec<i64> = world
        .queries
        .lock()
        .unwrap()
        .iter()
        .map(|query| query - start_ms)
        .collect();
    assert_eq!(queries, [0, 60_000, 95_000]);
}

#[test]
fn does_not_freshly_arm_a_failure_whose_reset_passed_days_ago() {
    let thread = failed_thread(5 * 24 * HOUR_MS, 4 * 24 * HOUR_MS);
    assert_eq!(limit_recovery_command(&thread, true, now_ms(), false), None);
    assert_eq!(limit_recovery_command(&thread, true, now_ms(), true), None);
}

#[test]
fn still_arms_a_failure_whose_reset_only_just_passed() {
    let thread = failed_thread(6 * HOUR_MS, HOUR_MS);
    let arm = limit_recovery_command(&thread, true, now_ms(), true).unwrap();
    assert_eq!(
        arm.to_string(),
        json!({
            "type": "thread.metadata.update",
            "commandId": format!("limit-arm:{}", identity()),
            "threadId": "thread:limited",
            "limitRecovery": {
                "runId": "run:limited",
                "resetAt": thread["usageLimitResetAt"],
                "autoResume": true,
                "snooze": false,
            },
        })
        .to_string()
    );
}

#[test]
fn arms_a_reset_that_is_exactly_24_hours_overdue() {
    let thread = failed_thread(30 * HOUR_MS, 24 * HOUR_MS);
    let arm = limit_recovery_command(&thread, true, now_ms(), false).unwrap();
    assert_eq!(arm["type"], "thread.metadata.update");
}

#[test]
fn does_not_arm_a_reset_that_is_24_hours_and_1ms_overdue() {
    let thread = failed_thread(30 * HOUR_MS, 24 * HOUR_MS + 1);
    assert_eq!(limit_recovery_command(&thread, true, now_ms(), false), None);
}

#[test]
fn arms_only_a_snooze_of_a_future_reset_without_auto_resume() {
    let past = failed_thread(6 * HOUR_MS, HOUR_MS);
    assert_eq!(limit_recovery_command(&past, false, now_ms(), true), None);
    let future = failed_thread(HOUR_MS, -HOUR_MS);
    assert_eq!(
        limit_recovery_command(&future, false, now_ms(), false),
        None
    );
    let arm = limit_recovery_command(&future, false, now_ms(), true).unwrap();
    assert_eq!(arm["limitRecovery"]["autoResume"], false);
    assert_eq!(arm["limitRecovery"]["snooze"], true);
}

#[test]
fn ignores_a_failure_without_a_usable_reset_time() {
    let thread = || failed_thread(6 * HOUR_MS, HOUR_MS);
    let failed_at = thread()["latestRunCompletedAt"].clone();
    for reset_at in [json!(null), json!(""), json!("soon"), failed_at] {
        let thread = with(thread(), "usageLimitResetAt", reset_at);
        assert_eq!(limit_recovery_command(&thread, true, now_ms(), false), None);
    }
}

#[test]
fn ignores_threads_that_are_not_waiting_on_a_limit() {
    let cases = [
        ("status", json!("idle")),
        ("lastErrorClass", json!("unknown")),
        ("latestRunId", json!(null)),
        ("latestRunId", json!("")),
        ("archivedAt", json!("2026-10-19T11:00:00.000Z")),
        ("settledOverride", json!("settled")),
        ("pendingRuntimeRequest", json!({ "id": "request" })),
    ];
    for (key, value) in cases {
        let thread = with(armed_thread(true, None), key, value);
        assert_eq!(
            limit_recovery_command(&thread, true, now_ms(), false),
            None,
            "{key}"
        );
    }
}

#[test]
fn waits_for_the_reset_of_an_armed_thread() {
    let thread = armed_thread(true, None);
    let early = now_ms() - 2 * HOUR_MS;
    assert_eq!(limit_recovery_command(&thread, true, early, false), None);
}

#[test]
fn waits_for_the_snooze_of_an_armed_thread_to_end() {
    let until = json!(format_iso_millis(now_ms() + 1));
    let thread = with(armed_thread(true, None), "snoozedUntil", until);
    assert_eq!(limit_recovery_command(&thread, true, now_ms(), false), None);
    assert!(limit_recovery_command(&thread, true, now_ms() + 1, false).is_some());
}

#[test]
fn does_not_resume_a_recovery_armed_without_auto_resume() {
    let thread = armed_thread(false, None);
    assert_eq!(limit_recovery_command(&thread, true, now_ms(), false), None);
}

#[test]
fn resumes_with_and_without_a_request_id() {
    let command = |delivery: &str, request_id: Option<&str>| {
        let mut fields = vec![
            ("type", json!("message.dispatch")),
            ("commandId", json!(format!("limit-resume:{delivery}"))),
            ("messageId", json!(format!("limit-resume:{delivery}"))),
            ("threadId", json!("thread:limited")),
            ("usageLimitContinuationOfRunId", json!("run:limited")),
        ];
        fields.extend(request_id.map(|id| ("usageLimitRecoveryRequestId", json!(id))));
        fields.extend([
            ("text", json!("Continue where you left off.")),
            ("attachments", json!([])),
            ("dispatchMode", json!({ "type": "start_immediately" })),
            ("createdBy", json!("agent")),
            ("creationSource", json!("server")),
        ]);
        let fields = fields.into_iter();
        Value::Object(fields.map(|(key, value)| (key.to_owned(), value)).collect()).to_string()
    };
    let resume = |request_id| {
        let thread = armed_thread(true, request_id);
        limit_recovery_command(&thread, false, now_ms(), false)
            .unwrap()
            .to_string()
    };
    assert_eq!(
        resume(None),
        command(&format!("{}:legacy", identity()), None)
    );
    assert_eq!(
        resume(Some("ask-1")),
        command(&format!("{}:ask-1", identity()), Some("ask-1"))
    );
}

#[tokio::test]
async fn two_sweeps_send_the_same_command_id() {
    let world = Arc::new(world_of(vec![armed_thread(true, None)]));
    let worker = worker(&world);
    worker.sweep().await.unwrap();
    worker.sweep().await.unwrap();
    let dispatched = world.dispatched.lock().unwrap();
    assert_eq!(dispatched.len(), 2);
    assert_eq!(dispatched[0]["commandId"], dispatched[1]["commandId"]);
}

#[tokio::test]
async fn an_invalidate_during_the_candidate_read_is_not_lost() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let world = Arc::new(world_of(Vec::new()));
    *world.gate.lock().unwrap() = Some((entered.clone(), release.clone()));
    let worker = worker(&world);
    let (swept, ()) = tokio::join!(worker.sweep(), async {
        entered.notified().await;
        receive(&worker, json!({ "type": "thread.metadata-updated" })).await;
        release.notify_one();
    });
    swept.unwrap();
    worker.sweep().await.unwrap();
    worker.sweep().await.unwrap();
    assert_eq!(world.queries.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_settings_change_wakes_it_after_the_event_stream_ended() {
    let world = Arc::new(world_of(Vec::new()));
    let worker = worker(&world);
    worker.sweep().await.unwrap();
    worker
        .listen(stream::empty().boxed(), stream::iter([()]).boxed())
        .await;
    worker.sweep().await.unwrap();
    assert_eq!(world.queries.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_failing_thread_does_not_stop_the_next() {
    let other = |thread: Value| with(thread, "id", json!("thread:other"));
    let fresh = failed_thread(6 * HOUR_MS, HOUR_MS);
    let world = Arc::new(World {
        failing_thread: Some("thread:limited"),
        ..world_of(vec![
            fresh.clone(),
            armed_thread(true, None),
            other(fresh),
            other(armed_thread(true, None)),
        ])
    });
    let worker = worker(&world);
    worker.sweep().await.unwrap();
    let armed: Vec<String> = world
        .armed
        .lock()
        .unwrap()
        .iter()
        .map(|input| input.thread_id.clone())
        .collect();
    assert_eq!(armed, ["thread:limited", "thread:other"]);
    assert_eq!(world.dispatched.lock().unwrap().len(), 2);
    // A sweep that acted records nothing.
    worker.sweep().await.unwrap();
    assert_eq!(world.queries.lock().unwrap().len(), 2);
}

/// The worker on the real orchestrator and store.
mod on_the_store {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::orchestrator::helpers::list;
    use crate::orchestrator::world::{World, WorldOptions, create, message};
    use crate::provider_session_manager::ProviderSessionClock as _;

    struct Threads(Arc<OrchestratorV2>);

    impl ThreadDispatch for Threads {
        fn dispatch<'a>(
            &'a self,
            command: &'a Value,
        ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
            Box::pin(async move { Ok(self.0.dispatch(command).await?) })
        }
    }

    async fn sweep_of_a_new_worker(world: &World) {
        let clock = world.clock.clone();
        let worker = UsageLimitRecoveryWorker::new(
            Arc::new(world.sql.clone()),
            Arc::new(Threads(world.orchestrator.clone())),
            world.orchestrator.clone(),
            world.settings.clone(),
            Arc::new(move || clock.now()),
        );
        worker.sweep().await.unwrap();
        world.settled().await;
    }

    async fn runs(world: &World) -> usize {
        list(&world.projection("a").await, "runs").len()
    }

    #[tokio::test]
    async fn a_limited_thread_goes_on_once_however_often_the_server_restarts() {
        let world = World::with(WorldOptions {
            settings: json!({ "autoResumeLimitedThreads": true, "snoozeLimitedThreads": false }),
            ..WorldOptions::default()
        });
        let world = world.await;
        world.dispatch(&create("a", json!({}))).await.unwrap();
        world.dispatch(&message("a", "1", json!({}))).await.unwrap();
        world.attached("a", 1, json!({})).await;
        world.running("a", 1).await;
        let reset_at = format_iso_millis(world.clock_millis() + HOUR_MS);
        world.failed("a", 1, json!({ "resetAt": reset_at })).await;

        for _ in 0..2 {
            sweep_of_a_new_worker(&world).await;
            let recovery = world.thread("a").await["limitRecovery"].take();
            assert_eq!(recovery["resetAt"], reset_at);
            assert_eq!(runs(&world).await, 1);
        }
        // The limit ends while no server runs.
        world.advance(2 * HOUR_MS);
        for _ in 0..2 {
            sweep_of_a_new_worker(&world).await;
            assert_eq!(runs(&world).await, 2);
        }
        let resumed = world.run("a", 2).await;
        let limited = world.run("a", 1).await;
        assert_eq!(resumed["usageLimitContinuationOfRunId"], limited["id"]);
    }
}
