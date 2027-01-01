use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use serde_json::json;
use tokio::sync::Notify;

use crate::effect_outbox::PendingOrchestrationEffectV2;

use super::*;

/// Claims the same effect each time and keeps saying that work is available.
struct FakeOutbox {
    effect: OrchestrationEffectV2,
    claim_fails: bool,
    /// What a locked write fails with.
    errcode: i64,
    /// The durable check signals the cancellation, if it was registered before.
    cancels_on_check: bool,
    /// The durable check finds the effect cancelled.
    cancelled_in_store: bool,
    /// A settle write succeeds once this many calls were made; zero keeps failing.
    settles_after: AtomicUsize,
    armed: AtomicBool,
    cancellation: Arc<Notify>,
    calls: Mutex<Vec<&'static str>>,
    claimed: Notify,
    retried_while_locked: Notify,
}

impl FakeOutbox {
    fn new(request: OrchestrationEffectRequestV2) -> Self {
        let now = "2026-10-03T12:00:00.000Z".to_owned();
        Self {
            effect: OrchestrationEffectV2 {
                id: "effect:worker".to_owned(),
                command_id: "command:worker".to_owned(),
                thread_id: "thread:worker".to_owned(),
                request,
                status: OrchestrationEffectStatusV2::Running,
                attempt_count: 1,
                available_at: now.clone(),
                lease_owner: Some("test-worker".to_owned()),
                created_at: now.clone(),
                updated_at: now,
                completed_at: None,
                last_error: None,
            },
            claim_fails: false,
            errcode: 5,
            cancels_on_check: false,
            cancelled_in_store: false,
            settles_after: AtomicUsize::new(0),
            armed: AtomicBool::new(false),
            cancellation: Arc::default(),
            calls: Mutex::default(),
            claimed: Notify::new(),
            retried_while_locked: Notify::new(),
        }
    }

    fn record(&self, call: &'static str) {
        self.calls.lock().unwrap().push(call);
    }

    fn calls(&self, call: &str) -> usize {
        let calls = self.calls.lock().unwrap();
        calls.iter().filter(|made| **made == call).count()
    }

    fn locked_write(&self, call: &'static str) -> BoxFuture<'_, Result<bool, EffectOutboxError>> {
        self.record(call);
        let made = self.calls(call);
        if made == 2 {
            self.retried_while_locked.notify_one();
        }
        let settles_after = self.settles_after.load(Ordering::SeqCst);
        let succeeds = settles_after > 0 && made >= settles_after;
        let errcode = self.errcode;
        let effect_id = self.effect.id.clone();
        Box::pin(async move {
            if succeeds {
                return Ok(true);
            }
            Err(EffectOutboxError {
                operation: call.to_owned(),
                effect_id: Some(effect_id),
                cause: Some(json!({ "errcode": errcode })),
            })
        })
    }
}

impl EffectOutboxV2Shape for FakeOutbox {
    fn await_available(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }

    fn notify_available(&self, _: Option<u64>) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }

    fn enqueue(
        &self,
        _: Vec<PendingOrchestrationEffectV2>,
    ) -> BoxFuture<'_, Result<(), EffectOutboxError>> {
        panic!("unused enqueue")
    }

    fn get(
        &self,
        _: String,
    ) -> BoxFuture<'_, Result<Option<OrchestrationEffectV2>, EffectOutboxError>> {
        if self.cancels_on_check && self.armed.load(Ordering::SeqCst) {
            self.cancellation.notify_one();
        }
        let mut effect = self.effect.clone();
        if self.cancelled_in_store {
            effect.status = OrchestrationEffectStatusV2::Cancelled;
        }
        Box::pin(async move { Ok(Some(effect)) })
    }

    fn list_by_command_id(
        &self,
        _: String,
    ) -> BoxFuture<'_, Result<Vec<OrchestrationEffectV2>, EffectOutboxError>> {
        panic!("unused listByCommandId")
    }

    fn first_steer(
        &self,
        _: String,
        _: String,
    ) -> BoxFuture<'_, Result<Option<OrchestrationEffectV2>, EffectOutboxError>> {
        panic!("unused firstSteer")
    }

    fn cancel_unsettled(
        &self,
        _: String,
        _: Vec<String>,
        _: String,
    ) -> BoxFuture<'_, Result<Vec<String>, EffectOutboxError>> {
        panic!("unused cancelUnsettled")
    }

    fn signal_cancellations(&self, _: Vec<String>) -> BoxFuture<'_, ()> {
        panic!("unused signalCancellations")
    }

    fn await_cancellation(&self, _: String) -> BoxFuture<'_, ()> {
        self.armed.store(true, Ordering::SeqCst);
        let cancellation = self.cancellation.clone();
        Box::pin(async move { cancellation.notified().await })
    }

    fn clear_cancellation(&self, _: String) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }

    fn await_settled(&self, _: String) -> BoxFuture<'_, Result<(), EffectOutboxError>> {
        panic!("unused awaitSettled")
    }

    fn reconcile_after_process_loss(&self) -> BoxFuture<'_, Result<(u64, u64), EffectOutboxError>> {
        panic!("unused reconcileAfterProcessLoss")
    }

    fn claim_next(
        &self,
        _: String,
        _: Option<bool>,
        _: Option<u32>,
    ) -> BoxFuture<'_, Result<Option<OrchestrationEffectV2>, EffectOutboxError>> {
        self.record("claim");
        self.claimed.notify_one();
        let claimed = if self.claim_fails {
            Err(EffectOutboxError {
                operation: "claimNext".to_owned(),
                effect_id: None,
                cause: None,
            })
        } else {
            Ok(Some(self.effect.clone()))
        };
        Box::pin(async move { claimed })
    }

    fn next_claimable_at(
        &self,
        _: Option<u32>,
    ) -> BoxFuture<'_, Result<Option<String>, EffectOutboxError>> {
        Box::pin(async { Ok(None) })
    }

    fn succeed(&self, _: String, _: String) -> BoxFuture<'_, Result<bool, EffectOutboxError>> {
        self.record("succeed");
        let effect_id = Some(self.effect.id.clone());
        let succeeds = self.cancels_on_check;
        Box::pin(async move {
            if succeeds {
                Ok(true)
            } else {
                Err(EffectOutboxError {
                    operation: "succeed".to_owned(),
                    effect_id,
                    cause: None,
                })
            }
        })
    }

    fn retry(
        &self,
        _: String,
        _: String,
        _: String,
        _: i64,
    ) -> BoxFuture<'_, Result<bool, EffectOutboxError>> {
        self.locked_write("retry")
    }

    fn fail(
        &self,
        _: String,
        _: String,
        _: String,
    ) -> BoxFuture<'_, Result<bool, EffectOutboxError>> {
        self.locked_write("fail")
    }

    fn prune_settled(&self) -> BoxFuture<'_, Result<u64, EffectOutboxError>> {
        panic!("unused pruneSettled")
    }
}

#[derive(Default)]
struct Counting(AtomicUsize);

impl EffectExecutor for Counting {
    fn execute(
        &self,
        _: OrchestrationEffectV2,
        _: bool,
    ) -> BoxFuture<'_, Result<(), EffectExecutionError>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

fn worker(outbox: &Arc<FakeOutbox>, executor: &Arc<Counting>) -> EffectWorker {
    EffectWorker::new(
        outbox.clone(),
        executor.clone(),
        "test-worker".to_owned(),
        Arc::new(|| 0),
    )
}

// apps/server/src/orchestration-v2/EffectWorker.test.ts:488
#[tokio::test]
async fn interrupts_settlement_retries_when_the_worker_shuts_down() {
    for (name, errcode, request, write) in [
        (
            "requeue",
            5,
            OrchestrationEffectRequestV2::ProviderRuntimeContinue {
                source_run_id: "run".to_owned(),
                process_loss_count: None,
                cause: None,
            },
            "retry",
        ),
        (
            "terminalize",
            // SQLITE_LOCKED_SHAREDCACHE
            262,
            OrchestrationEffectRequestV2::ProviderTurnStart {
                run_id: "run".to_owned(),
            },
            "fail",
        ),
        (
            "requeue full disk",
            SQLITE_FULL,
            OrchestrationEffectRequestV2::ProviderRuntimeContinue {
                source_run_id: "run".to_owned(),
                process_loss_count: None,
                cause: None,
            },
            "retry",
        ),
        (
            "terminalize full disk",
            SQLITE_FULL,
            OrchestrationEffectRequestV2::ProviderTurnStart {
                run_id: "run".to_owned(),
            },
            "fail",
        ),
    ] {
        let mut outbox = FakeOutbox::new(request);
        outbox.errcode = errcode;
        let outbox = Arc::new(outbox);
        let executor = Arc::new(Counting::default());
        let worker = worker(&outbox, &executor);
        let (stop, shutdown) = watch::channel(false);
        let stopping = async {
            outbox.retried_while_locked.notified().await;
            stop.send(true).expect(name);
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(worker.run(shutdown, None), stopping)
        })
        .await
        .expect(name);
        assert!(outbox.calls(write) >= 2, "{name}");
        // A settle that gives up lets the slot claim again.
        assert_eq!(outbox.calls("claim"), 1, "{name}");
        drop(worker);
        // The retrying task held the other reference.
        assert_eq!(Arc::strong_count(&outbox), 1, "{name}");
    }
}

// apps/server/src/orchestration-v2/EffectWorker.test.ts:545
#[tokio::test]
async fn retries_settlement_after_a_full_disk_error_and_succeeds() {
    let mut outbox = FakeOutbox::new(OrchestrationEffectRequestV2::ProviderRuntimeContinue {
        source_run_id: "run".to_owned(),
        process_loss_count: None,
        cause: None,
    });
    outbox.errcode = SQLITE_FULL;
    outbox.settles_after.store(2, Ordering::SeqCst);
    let outbox = Arc::new(outbox);
    struct Failing(AtomicUsize);
    impl EffectExecutor for Failing {
        fn execute(
            &self,
            _: OrchestrationEffectV2,
            _: bool,
        ) -> BoxFuture<'_, Result<(), EffectExecutionError>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err(EffectExecutionError::Retry("disk full".to_owned())) })
        }
    }
    let executor = Arc::new(Failing(AtomicUsize::new(0)));
    let worker = EffectWorker::new(
        outbox.clone(),
        executor.clone(),
        "test-worker".to_owned(),
        Arc::new(|| 0),
    );
    assert!(worker.run_once(false, None).await.unwrap());
    assert_eq!(executor.0.load(Ordering::SeqCst), 1);
    assert_eq!(outbox.calls("retry"), 2);
    assert_eq!(outbox.calls("claim"), 1);
}

#[tokio::test]
async fn arms_cancellation_before_the_durable_pre_execution_check() {
    let mut outbox = FakeOutbox::new(OrchestrationEffectRequestV2::TerminalCleanup);
    outbox.cancels_on_check = true;
    let outbox = Arc::new(outbox);
    let executor = Arc::new(Counting::default());
    assert!(
        worker(&outbox, &executor)
            .run_once(false, None)
            .await
            .unwrap()
    );
    assert_eq!(executor.0.load(Ordering::SeqCst), 0);
    assert_eq!(outbox.calls("succeed"), 0);
}

#[tokio::test]
async fn does_not_execute_an_effect_that_was_cancelled_before_its_claim_was_watched() {
    let mut outbox = FakeOutbox::new(OrchestrationEffectRequestV2::ProviderTurnStart {
        run_id: "run".to_owned(),
    });
    outbox.cancelled_in_store = true;
    let outbox = Arc::new(outbox);
    let executor = Arc::new(Counting::default());
    assert!(
        worker(&outbox, &executor)
            .run_once(false, None)
            .await
            .unwrap()
    );
    assert_eq!(executor.0.load(Ordering::SeqCst), 0);
    assert_eq!(outbox.calls("succeed"), 0);
}

#[tokio::test]
async fn a_failed_claim_cools_off_although_work_is_announced() {
    let mut outbox = FakeOutbox::new(OrchestrationEffectRequestV2::TerminalCleanup);
    outbox.claim_fails = true;
    let outbox = Arc::new(outbox);
    let executor = Arc::new(Counting::default());
    let worker = worker(&outbox, &executor);
    let (stop, shutdown) = watch::channel(false);
    let checking = async {
        outbox.claimed.notified().await;
        // Enough turns of the single-threaded runtime for a slot that does not cool off to claim
        // again.
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert_eq!(outbox.calls("claim"), 1);
        stop.send(true).unwrap();
    };
    tokio::join!(worker.run(shutdown, None), checking);
}
