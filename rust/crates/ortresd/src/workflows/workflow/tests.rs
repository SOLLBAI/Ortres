#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use tokio::sync::Notify;

use super::ask_kinds::{
    DefinitionServices, EnginePayload, Invoked, Outcome, RunEnd, WorkflowDefinition,
    WorkflowOptions, engine_tag, invoke, layer_definition, run_context, workflow,
};
use super::sleep::{WaitOptions, skip, sleep, stop, tags, title, wait, wait_as, wake_of};
use super::*;
use crate::workflows::step_services::{
    EngineLinkCurrent, KeyValues, layer_engine_link, layer_key_values,
};
use crate::workflows::triggers::every;
use crate::workflows::workflow_store::tests::Fixture;
use crate::workflows::workflow_store::waits::MailPut;
use crate::workflows::workflow_store::{RunRow, RunStarted, StepRow};
use crate::workflows::workflows::{
    SignalAddress, SignalOptions, SignalOutcome, StartOptions, StartResult, WrittenText,
};

#[derive(Default)]
struct Journal {
    activities: HashMap<String, Value>,
    /// Every activity that ran, stored or not.
    ran: Vec<String>,
    deferreds: HashMap<String, Value>,
    clocks: HashMap<String, i64>,
    failed: Option<Cause>,
    suspended: Arc<Notify>,
}

/// An engine that keeps its journal in memory. Dropping a pass is what a restart does to a body.
#[derive(Clone)]
struct Engine {
    journal: Arc<Mutex<Journal>>,
    clock: Clock,
}

impl Engine {
    fn journal<T>(&self, read: impl FnOnce(&mut Journal) -> T) -> T {
        read(&mut self.journal.lock().unwrap())
    }

    /// Runs `body` from its start: what it returned, or nothing when it was suspended.
    async fn pass<T>(&self, body: impl Future<Output = T>) -> Option<T> {
        let suspended = Arc::new(Notify::new());
        self.journal(|journal| {
            journal.suspended = Arc::clone(&suspended);
            journal.failed = None;
        });
        tokio::select! {
            biased;
            value = body => Some(value),
            () = suspended.notified() => None,
        }
    }

    fn suspend<T: Send + 'static>(&self) -> BoxFuture<'static, T> {
        self.journal(|journal| journal.suspended.notify_one());
        std::future::pending().boxed()
    }

    fn wake(&self, name: &str, value: Value) {
        let deferred = wake_of(name);
        self.journal(|journal| {
            journal.deferreds.entry(deferred).or_insert(value);
        });
    }

    fn ran(&self) -> Vec<String> {
        self.journal(|journal| journal.ran.clone())
    }
}

impl WorkflowInstance for Engine {
    fn activity(
        &self,
        name: &str,
        execute: BoxFuture<'static, Result<Value, Cause>>,
    ) -> BoxFuture<'static, Value> {
        if let Some(stored) = self.journal(|journal| journal.activities.get(name).cloned()) {
            return std::future::ready(stored).boxed();
        }
        let (engine, name) = (self.clone(), name.to_owned());
        let done = tokio::spawn(async move {
            engine.journal(|journal| journal.ran.push(name.clone()));
            let done = execute.await;
            engine.journal(|journal| match &done {
                Ok(value) => {
                    journal.activities.insert(name, value.clone());
                }
                Err(cause) => journal.failed = Some(cause.clone()),
            });
            done
        });
        let engine = self.clone();
        async move {
            match done.await.unwrap() {
                Ok(value) => value,
                Err(_) => engine.suspend().await,
            }
        }
        .boxed()
    }

    fn deferred_token(&self, deferred: &str) -> String {
        format!("token of {deferred}")
    }

    fn deferred_await(&self, deferred: &str) -> BoxFuture<'static, Value> {
        match self.journal(|journal| journal.deferreds.get(deferred).cloned()) {
            Some(value) => std::future::ready(value).boxed(),
            None => self.suspend(),
        }
    }

    fn deferred_succeed(&self, token: &str, value: Value) -> BoxFuture<'static, Result<(), Cause>> {
        let deferred = token.strip_prefix("token of ").unwrap().to_owned();
        self.journal(|journal| {
            journal.deferreds.entry(deferred).or_insert(value);
        });
        std::future::ready(Ok(())).boxed()
    }

    fn clock_sleep(&self, name: &str, duration: Duration) -> BoxFuture<'static, ()> {
        let now = (self.clock)();
        let wakes = now + i64::try_from(duration.as_millis()).unwrap();
        let wakes = self.journal(|journal| *journal.clocks.entry(name.to_owned()).or_insert(wakes));
        if now >= wakes {
            return std::future::ready(()).boxed();
        }
        self.suspend()
    }
}

/// One run of the workflow `fix`, with its store and its engine.
pub(super) struct Bench {
    fixture: Fixture,
    engine: Engine,
    services: DefinitionServices,
    /// The rests between tries, none of which is slept.
    rested: Arc<Mutex<Vec<Duration>>>,
}

const RUN: &str = "run-1";

impl Bench {
    fn new() -> Self {
        let fixture = Fixture::new();
        let clock: Clock = {
            let now = Arc::clone(&fixture.now);
            Arc::new(move || now.load(Ordering::SeqCst))
        };
        let rested: Arc<Mutex<Vec<Duration>>> = Arc::default();
        let rests = Arc::clone(&rested);
        Self {
            engine: Engine {
                journal: Arc::default(),
                clock: Arc::clone(&clock),
            },
            services: DefinitionServices {
                store: fixture.store.clone(),
                key_values: layer_key_values(fixture.sql.clone(), Arc::clone(&clock)),
                link: layer_engine_link(),
                forge: None,
                clock,
                sleep: Arc::new(move |rest| {
                    rests.lock().unwrap().push(rest);
                    std::future::ready(()).boxed()
                }),
            },
            fixture,
            rested,
        }
    }

    /// With the run already listed, for the primitives alone.
    pub(super) async fn listed() -> Self {
        let bench = Self::new();
        let started = RunStarted {
            run_id: RUN.to_owned(),
            workflow: "fix".to_owned(),
            version: 1.0,
            engine_tag: "fix@1".to_owned(),
            idempotency_key: "k".to_owned(),
            input: json!({}),
            parent: None,
        };
        bench.fixture.store.run_started(&started).await.unwrap();
        bench
    }

    /// What a body is called with, new for each pass.
    pub(super) fn context(&self) -> RunContext {
        let instance = Arc::new(self.engine.clone());
        run_context("fix@1", "fix", &self.services, RUN.to_owned(), instance)
    }

    async fn row(&self) -> RunRow {
        self.fixture.store.run(RUN).await.unwrap().unwrap()
    }

    async fn status(&self) -> (String, Option<String>) {
        let row = self.row().await;
        (row.status.clone(), row.detail.clone())
    }

    async fn only_step(&self) -> StepRow {
        let mut steps = self.fixture.store.steps(RUN).await.unwrap();
        assert_eq!(steps.len(), 1);
        steps.remove(0)
    }

    /// Runs `definition` once more from its start, as the engine does.
    async fn execute<P, A>(
        &self,
        definition: &Arc<WorkflowDefinition<P, A>>,
        input: Value,
    ) -> Option<Result<Outcome, Cause>>
    where
        P: Clone + Send + Sync + 'static,
        A: Send + Sync + 'static,
    {
        let handler = layer_definition(Arc::clone(definition), self.services.clone());
        let payload = EnginePayload {
            idempotency_key: "k".to_owned(),
            input,
        };
        let instance = Arc::new(self.engine.clone());
        self.engine
            .pass(handler(payload, RUN.to_owned(), instance))
            .await
    }
}

fn some(status: &str, detail: &str) -> (String, Option<String>) {
    (status.to_owned(), Some(detail.to_owned()))
}

fn returning<A: Serialize + DeserializeOwned + 'static>() -> StepOptions<A> {
    StepOptions {
        returns: codec_of(),
        retry: None,
        pool: None,
    }
}

/// Code that answers each try from `answers`, and counts the tries.
fn answering<A: Clone + Send + Sync + 'static>(
    answers: Vec<Result<A, Cause>>,
) -> (StepCode<A>, Arc<AtomicUsize>) {
    let tries = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&tries);
    let code = Arc::new(move |_: InStep| {
        let answer = answers[counted.fetch_add(1, Ordering::SeqCst)].clone();
        std::future::ready(answer).boxed()
    });
    (code, tries)
}

fn failing(message: &str) -> Cause {
    Cause::Fail(json!({ "_tag": "Refused", "message": message }))
}

fn message(cause: Result<impl Sized, Cause>) -> String {
    match cause {
        Ok(_) => panic!("it did not fail"),
        Err(cause) => text(&cause),
    }
}

#[test]
fn error_text_cuts_at_2_000_units_without_leaving_half_an_emoji() {
    let long = format!("{}\u{1F680}tail", "a".repeat(1_999));
    assert_eq!(text(&Cause::Fail(json!(long))), "a".repeat(1_999));
    let cause = format!("{}\u{1F680}tail", "a".repeat(1_992));
    assert_eq!(
        text(&Cause::Fail(json!({ "message": "outer", "cause": cause }))),
        format!("outer: {}", "a".repeat(1_992))
    );
}

#[test]
fn an_error_is_said_by_its_message_then_its_reason_and_what_caused_it() {
    // Each beside what `text` answers in TypeScript for the same value.
    for (error, said) in [
        (json!("s"), "s"),
        (json!(1), "1"),
        (json!(1e21), "1e+21"),
        (json!(true), "true"),
        (json!(null), "null"),
        (json!([]), "Unknown error"),
        (json!({}), "Unknown error"),
        (json!({ "message": "", "reason": "r" }), "r"),
        (json!({ "message": "m", "cause": null }), "m: null"),
        (json!({ "message": "m" }), "m"),
        (json!({ "reason": 3 }), "Unknown error"),
        (
            json!({ "message": "a", "cause": { "message": "b", "cause": "c" } }),
            "a: b: c",
        ),
    ] {
        assert_eq!(text(&Cause::Fail(error.clone())), said);
        assert_eq!(text(&Cause::Die(error)), said);
    }
    let failed = StepFailed {
        step: "push".to_owned(),
        reason: "no".to_owned(),
    };
    assert_eq!(text(&Cause::StepFailed(failed)), "push: no");
    assert_eq!(text(&stop("enough")), "enough");
}

#[test]
fn a_cause_never_prints_the_fields_of_an_error() {
    let error = Cause::Fail(json!({ "message": "refused", "token": "s3cret" }));
    let failed: Result<(), Cause> = Err(error);
    assert_eq!(format!("{failed:?}"), "Err(Cause(\"refused\"))");
}

#[test]
fn a_value_that_does_not_fit_is_never_quoted() {
    let refused = |value: Value| codec_of::<ChildEnd>().decode(&value).err().unwrap().message;
    let outcomes = "Expected one of `completed`, `stopped`, `skipped`, `cancelled`";
    assert_eq!(
        refused(json!({ "outcome": "s3cret, expected x", "value": 1 })),
        outcomes
    );
    let reason = json!({ "outcome": "stopped", "value": 1, "reason": ["s3cret"] });
    assert!(!refused(reason).contains("s3cret"));
    assert_eq!(
        refused(json!({ "outcome": "stopped" })),
        "missing field `value`"
    );
    // TypeScript reads a null reason as none.
    let read = codec_of::<ChildEnd>().decode(&json!({
        "outcome": "stopped",
        "value": null,
        "reason": null,
    }));
    assert_eq!(read.unwrap().reason, None);
}

#[tokio::test]
async fn a_step_or_sleep_with_an_option_it_cannot_read_says_which_and_what_it_takes() {
    let options = json!({ "returns": {}, "retry": { "times": 2, "shedule": 1 } });
    let refused = check_step_options("step(\"push\")", &options).unwrap_err();
    assert_eq!(
        refused,
        "step(\"push\")'s retry does not take `shedule`. It takes `times`, `schedule`."
    );
    let refused = check_step_options("step(\"push\")", &json!({ "retries": 2 })).unwrap_err();
    assert_eq!(
        refused,
        "step(\"push\") does not take `retries`. It takes `returns`, `retry`, `pool`."
    );
    let bench = Bench::listed().await;
    let slept = sleep(&bench.context(), "z", &json!("soon")).await;
    assert_eq!(
        message(slept),
        "sleep(\"z\") cannot read \"soon\" as a duration. Write one such as \"5 minutes\"."
    );
}

#[tokio::test]
async fn an_infinite_wait_timeout_opens_no_deadline_and_an_infinite_sleep_waits() {
    let bench = Bench::listed().await;
    let options = WaitOptions {
        timeout: Some(crate::workflows::options::wait_of(f64::INFINITY)),
        ..waiting()
    };
    assert_eq!(wait_on_go(&bench, &options).await, None);
    let open = bench
        .fixture
        .store
        .wait_at(&at_wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(open.deadline, None);

    let bench = Bench::listed().await;
    let run = bench.context();
    assert!(
        bench
            .engine
            .pass(sleep(&run, "forever", &json!("Infinity")))
            .await
            .is_none()
    );
    assert_eq!(bench.status().await, some("waiting", "sleep forever"));
    assert_eq!(
        bench.only_step().await.detail.as_deref(),
        Some("9999-12-31T23:59:59.999Z")
    );
}

#[tokio::test]
async fn a_name_is_taken_once_per_pass_and_the_cleanup_steps_name_never() {
    let bench = Bench::listed().await;
    let run = bench.context();
    claim(&run, "push", false).unwrap();
    assert_eq!(
        message(claim(&run, "push", false)),
        "Two steps in workflow fix are named \"push\". Names are unique in a run."
    );
    assert_eq!(
        message(claim(&run, END_STEP, false)),
        "\"onEnd\" is the name of workflow fix's cleanup step. Name this step something else."
    );
    claim(&run, END_STEP, true).unwrap();
    // A replay walks the same names again.
    claim(&bench.context(), "push", false).unwrap();
}

#[tokio::test]
async fn a_replay_returns_what_a_step_stored_and_does_not_run_it_again() {
    let bench = Bench::listed().await;
    let (code, tries) = answering(vec![Ok(json!({ "sha": "abc" }))]);
    for _ in 0..3 {
        let run = bench.context();
        let pushed = step(&run, "push", returning(), Arc::clone(&code));
        let pushed = bench.engine.pass(pushed).await.unwrap().unwrap();
        assert_eq!(pushed, json!({ "sha": "abc" }));
    }
    assert_eq!(tries.load(Ordering::SeqCst), 1);
    assert_eq!(bench.engine.ran(), ["step/push"]);
    let step = bench.only_step().await;
    assert_eq!(
        (step.kind.as_str(), step.status.as_str()),
        ("step", "completed")
    );
    assert_eq!((step.attempts, step.detail), (1, None));
    assert_eq!(step.result_json.as_deref(), Some("{\"sha\":\"abc\"}"));
}

#[tokio::test]
async fn a_step_cut_off_with_its_body_still_stores_its_result() {
    let bench = Bench::listed().await;
    let (started, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let tries = Arc::new(AtomicUsize::new(0));
    let code: StepCode<u32> = {
        let (started, go, tries) = (started.clone(), go.clone(), tries.clone());
        Arc::new(move |_| {
            let (started, go) = (started.clone(), go.clone());
            tries.fetch_add(1, Ordering::SeqCst);
            async move {
                started.notify_one();
                go.notified().await;
                Ok(7)
            }
            .boxed()
        })
    };
    let run = bench.context();
    tokio::select! {
        _ = step(&run, "push", returning(), Arc::clone(&code)) => panic!("it was not let go"),
        () = started.notified() => {}
    }
    // The body is gone and its step is not: whoever cleans up waits for it.
    let in_flight = bench.services.link.in_flight.clone();
    assert!(in_flight.busy(RUN));
    go.notify_one();
    in_flight.settled(RUN).await;
    assert!(!in_flight.busy(RUN));
    let run = bench.context();
    let pushed = bench.engine.pass(step(&run, "push", returning(), code));
    assert_eq!(pushed.await.unwrap().unwrap(), 7);
    assert_eq!(tries.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_failed_step_pauses_the_run_and_runs_again_once_it_is_resumed() {
    let bench = Bench::listed().await;
    let (code, tries) = answering(vec![Err(failing("offline")), Ok(1)]);
    let run = bench.context();
    let pushed = step(&run, "push", returning(), Arc::clone(&code));
    assert!(bench.engine.pass(pushed).await.is_none());
    assert_eq!(bench.status().await, some("paused", "push: offline"));
    assert_eq!(bench.row().await.held, 0);
    let step_row = bench.only_step().await;
    assert_eq!(step_row.status, "failed");
    assert_eq!(step_row.detail.as_deref(), Some("offline"));
    let failed = bench.engine.journal(|journal| journal.failed.take());
    assert!(matches!(failed, Some(Cause::StepFailed(_))));

    bench.fixture.store.run_unpaused(RUN, None).await.unwrap();
    let run = bench.context();
    let pushed = bench.engine.pass(step(&run, "push", returning(), code));
    assert_eq!(pushed.await.unwrap().unwrap(), 1);
    assert_eq!(tries.load(Ordering::SeqCst), 2);
    let step_row = bench.only_step().await;
    assert_eq!(
        (step_row.status.as_str(), step_row.attempts),
        ("completed", 2)
    );
    assert_eq!(step_row.detail, None);
}

#[tokio::test]
async fn a_failure_is_tried_again_as_often_as_asked_and_a_defect_never() {
    let schedule: RetrySchedule = Arc::new(|attempt| Some(Duration::from_secs(u64::from(attempt))));
    let retried = |answers: Vec<Result<u32, Cause>>, times, schedule| async move {
        let bench = Bench::listed().await;
        let (code, tries) = answering(answers);
        let options = StepOptions {
            returns: codec_of(),
            retry: Some(StepRetry { times, schedule }),
            pool: None,
        };
        let run = bench.context();
        let ended = bench.engine.pass(step(&run, "push", options, code)).await;
        let attempts = bench.only_step().await.attempts;
        assert_eq!(
            i64::try_from(tries.load(Ordering::SeqCst)).unwrap(),
            attempts
        );
        let rested = bench.rested.lock().unwrap().clone();
        (ended.map(Result::unwrap), attempts, rested)
    };
    let no = || Err(failing("offline"));
    let rests = |seconds: &[u64]| -> Vec<Duration> {
        seconds.iter().copied().map(Duration::from_secs).collect()
    };
    let some = Some(schedule);
    let second = retried(vec![no(), no(), Ok(3)], 2, some.clone()).await;
    assert_eq!(second, (Some(3), 3, rests(&[1, 2])));
    let used_up = retried(vec![no(), no(), Ok(3)], 1, some).await;
    assert_eq!(used_up, (None, 2, rests(&[1])));
    let at_once = retried(vec![no(), Ok(3)], 1, None).await;
    assert_eq!(at_once, (Some(3), 2, rests(&[])));
    let done: RetrySchedule = Arc::new(|_| None);
    let schedule_over = retried(vec![no(), Ok(3)], 5, Some(done)).await;
    assert_eq!(schedule_over, (None, 1, rests(&[])));
    let defect = retried(vec![Err(Cause::die("broken")), Ok(3)], 5, None).await;
    assert_eq!(defect, (None, 1, rests(&[])));
}

#[tokio::test]
async fn step_try_gives_the_body_the_reason_and_a_replay_the_same_one() {
    let bench = Bench::listed().await;
    let (code, tries) = answering::<u32>(vec![Err(failing("offline")), Ok(1)]);
    for _ in 0..2 {
        let run = bench.context();
        let tried = step_try(&run, "push", returning(), Arc::clone(&code));
        let tried = bench.engine.pass(tried).await.unwrap().unwrap();
        let StepAttempt::Failed { reason } = tried else {
            panic!("it did not fail");
        };
        assert_eq!(reason, "offline");
    }
    assert_eq!(tries.load(Ordering::SeqCst), 1);
    assert_eq!(bench.status().await.0, "running");
    let row = bench.only_step().await;
    assert_eq!(row.status, "completed");
    assert_eq!(
        row.result_json.as_deref(),
        Some("{\"outcome\":\"failed\",\"reason\":\"offline\"}")
    );

    let run = bench.context();
    let (code, _) = answering(vec![Ok(5)]);
    let tried = step_try(&run, "pull", returning(), code);
    let tried = bench.engine.pass(tried).await.unwrap().unwrap();
    assert!(tried == StepAttempt::Done { value: 5 });
}

#[tokio::test]
async fn a_result_that_does_not_encode_fails_its_step_before_it_is_marked_done() {
    let bench = Bench::listed().await;
    let refuses = Codec::new(
        |_: &u32| {
            Err(SchemaError {
                message: "Expected a value that JSON holds".to_owned(),
            })
        },
        |_| Ok(0),
    );
    let options = StepOptions {
        returns: refuses,
        retry: None,
        pool: None,
    };
    let (code, _) = answering(vec![Ok(1)]);
    let run = bench.context();
    let pushed = bench.engine.pass(step(&run, "push", options, code)).await;
    assert!(pushed.is_none());
    let row = bench.only_step().await;
    assert_eq!((row.status.as_str(), row.result_json), ("failed", None));
    assert_eq!(
        row.detail.as_deref(),
        Some("Expected a value that JSON holds")
    );
}

#[tokio::test]
async fn a_retried_step_sends_the_signals_it_sent_before_under_the_same_ids() {
    let bench = Bench::listed().await;
    let sent: Arc<Mutex<Vec<String>>> = Arc::default();
    let ids = Arc::clone(&sent);
    link(&bench, move |engine| {
        engine.signal = Arc::new(move |_, _, SignalOptions { id, .. }| {
            ids.lock().unwrap().push(id);
            std::future::ready(Ok(SignalOutcome::Buffered)).boxed()
        });
    });
    let tries = Arc::new(AtomicUsize::new(0));
    let code: StepCode<()> = Arc::new(move |services| {
        let first = tries.fetch_add(1, Ordering::SeqCst) == 0;
        async move {
            let address = SignalAddress::Workflow {
                workflow: "fix".to_owned(),
                channel: "ready".into(),
            };
            for _ in 0..2 {
                let signals = &services.signals;
                signals.send(address.clone(), json!(1), None, None).await?;
            }
            if first {
                Err(failing("offline"))
            } else {
                Ok(())
            }
        }
        .boxed()
    });
    let options = StepOptions {
        returns: codec_of(),
        retry: Some(StepRetry {
            times: 1,
            schedule: None,
        }),
        pool: None,
    };
    let run = bench.context();
    let sending = bench.engine.pass(step(&run, "tell", options, code)).await;
    sending.unwrap().unwrap();
    let id = |n| format!("run-1/tell/signal/key/fix/ready/{n}");
    assert_eq!(*sent.lock().unwrap(), [id(0), id(1), id(0), id(1)]);
}

/// Brings an engine up that refuses everything but what `change` gives it.
fn link(bench: &Bench, change: impl FnOnce(&mut EngineLinkCurrent)) {
    fn no<T: Send + 'static>() -> BoxFuture<'static, Result<T, Cause>> {
        std::future::ready(Err(Cause::die("not in this test"))).boxed()
    }
    let mut engine = EngineLinkCurrent {
        signal: Arc::new(|_, _, _| no()),
        signal_all: Arc::new(|_, _| no()),
        start: Arc::new(|_, _, _| no()),
        cancel: Arc::new(|_, _| no()),
        list: Arc::new(|_| no()),
        ended: Arc::new(|_| std::future::ready(Ok(())).boxed()),
        watch_turn: Arc::new(|_, _| no()),
        pool: Arc::new(|_, _, _| no()),
    };
    change(&mut engine);
    bench.services.link.set_current(Some(engine));
}

#[tokio::test]
async fn a_sleep_that_spans_a_restart_wakes_when_it_first_said() {
    let bench = Bench::listed().await;
    let asleep = async || {
        let run = bench.context();
        let minute = json!("1 minute");
        let slept = sleep(&run, "nap", &minute);
        bench.engine.pass(slept).await.is_none()
    };
    assert!(asleep().await);
    assert_eq!(bench.status().await, some("waiting", "sleep nap"));
    let row = bench.only_step().await;
    assert_eq!(
        (row.kind.as_str(), row.status.as_str()),
        ("sleep", "running")
    );
    assert_eq!(row.detail.as_deref(), Some("1970-01-01T00:01:00.000Z"));
    // Restarted halfway: the rest of the minute is left, not a new one.
    bench.fixture.adjust(59_999);
    assert!(asleep().await);
    assert_eq!(
        bench.only_step().await.detail.as_deref(),
        Some("1970-01-01T00:01:00.000Z")
    );
    bench.fixture.adjust(1);
    assert!(!asleep().await);
    assert!(!asleep().await);
    assert_eq!(bench.status().await, ("running".to_owned(), None));
    let row = bench.only_step().await;
    assert_eq!((row.status.as_str(), row.attempts), ("completed", 1));
    assert_eq!(bench.engine.ran(), ["sleep/nap/open", "sleep/nap/close"]);
}

fn waiting() -> WaitOptions<u32> {
    WaitOptions {
        returns: codec_of(),
        schema: json!({ "type": "integer" }),
        timeout: None,
        channel: None,
        request: None,
        watch: None,
    }
}

/// One pass over a body that only waits on `go`.
async fn wait_on_go(bench: &Bench, options: &WaitOptions<u32>) -> Option<Option<u32>> {
    let run = bench.context();
    let woken = bench.engine.pass(wait(&run, "go", options)).await;
    woken.map(Result::unwrap)
}

fn at_wait() -> SignalAddress {
    SignalAddress::Run {
        run_id: RUN.to_owned(),
        wait: "go".to_owned(),
    }
}

async fn put(bench: &Bench, signal_id: &str, address: SignalAddress, value: &str) {
    let mail = MailPut {
        signal_id: signal_id.to_owned(),
        address,
        value_json: value.to_owned(),
        expires_at: "2999-01-01T00:00:00.000Z".to_owned(),
    };
    bench.fixture.store.mail_put(&mail).await.unwrap();
}

#[tokio::test]
async fn the_first_of_two_signals_ends_a_wait_and_a_replay_reads_that_one() {
    let bench = Bench::listed().await;
    let options = WaitOptions {
        channel: Some("ready".into()),
        request: Some(json!({ "title": "Go?" })),
        watch: Some(json!({ "kind": "turn" })),
        timeout: Some(Duration::from_secs(60)),
        ..waiting()
    };
    let run = bench.context();
    let asked = wait_as(&run, "ask", "go", &options);
    assert!(bench.engine.pass(asked).await.is_none());
    assert_eq!(bench.status().await, some("waiting", "go"));
    assert_eq!(bench.only_step().await.kind, "ask");
    let store = &bench.fixture.store;
    let at_channel = SignalAddress::Workflow {
        workflow: "fix".to_owned(),
        channel: "ready".into(),
    };
    let open = store.wait_at(&at_channel).await.unwrap().unwrap();
    assert_eq!(open.token, "token of wait/go");
    assert_eq!(open.schema_json, "{\"type\":\"integer\"}");
    assert_eq!(open.request_json.as_deref(), Some("{\"title\":\"Go?\"}"));
    assert_eq!(open.watch_json.as_deref(), Some("{\"kind\":\"turn\"}"));
    assert_eq!(open.deadline.as_deref(), Some("1970-01-01T00:01:00.000Z"));

    // As the engine's `signal` does: claim the wait, and wake it only with what claimed it.
    for (value, id, claims) in [(1, "s1", true), (2, "s2", false)] {
        let woke = json!({ "expired": false, "value": value });
        let claimed = store.wait_signalled(RUN, "go", &woke, Some(id));
        assert_eq!(claimed.await.unwrap(), claims);
        bench.engine.wake("go", woke);
    }
    assert_eq!(wait_on_go(&bench, &options).await, Some(Some(1)));
    assert_eq!(wait_on_go(&bench, &options).await, Some(Some(1)));
    assert_eq!(bench.engine.ran(), ["wait/go/open", "wait/go/close"]);
    assert_eq!(store.wait_at(&at_wait()).await.unwrap().map(drop), None);
    let row = bench.only_step().await;
    assert_eq!((row.status.as_str(), row.detail), ("completed", None));
    assert_eq!(row.result_json.as_deref(), Some("1"));
    assert_eq!(bench.status().await, ("running".to_owned(), None));
}

#[tokio::test]
async fn a_wait_whose_timeout_passed_gives_nothing_and_says_so() {
    let bench = Bench::listed().await;
    assert_eq!(wait_on_go(&bench, &waiting()).await, None);
    bench
        .engine
        .wake("go", json!({ "expired": true, "value": null }));
    assert_eq!(wait_on_go(&bench, &waiting()).await, Some(None));
    let row = bench.only_step().await;
    assert_eq!(row.detail.as_deref(), Some("timed out"));
    assert_eq!(row.result_json, None);
}

#[tokio::test]
async fn a_signal_sent_before_its_wait_opened_is_delivered_when_it_opens() {
    let bench = Bench::listed().await;
    put(&bench, "s1", at_wait(), "4").await;
    put(&bench, "s2", at_wait(), "5").await;
    assert_eq!(wait_on_go(&bench, &waiting()).await, Some(Some(4)));
    // One wait takes one signal, and the other stays for the next.
    let store = &bench.fixture.store;
    let kept = store.mail_next(&[at_wait()], &HashSet::new()).await;
    assert_eq!(kept.unwrap().unwrap().signal_id, "s2");
    assert!(store.signal_seen("s1").await.unwrap());
}

#[tokio::test]
async fn early_mail_a_wait_cannot_read_is_dropped_from_it_and_kept_on_a_channel() {
    let bench = Bench::listed().await;
    let channel = SignalAddress::Workflow {
        workflow: "fix".to_owned(),
        channel: "ready".into(),
    };
    put(&bench, "s1", at_wait(), "\"soon\"").await;
    put(&bench, "s2", channel.clone(), "\"later\"").await;
    let options = WaitOptions {
        channel: Some("ready".into()),
        ..waiting()
    };
    assert_eq!(wait_on_go(&bench, &options).await, None);
    let store = &bench.fixture.store;
    let none = HashSet::new();
    assert!(
        store
            .mail_next(&[at_wait()], &none)
            .await
            .unwrap()
            .is_none()
    );
    let kept = store.mail_next(&[channel], &none).await.unwrap().unwrap();
    assert_eq!(kept.signal_id, "s2");
}

#[tokio::test]
async fn a_wait_on_a_channel_that_is_a_number_takes_what_was_sent_to_that_number() {
    let bench = Bench::listed().await;
    let at_channel = |channel: WrittenText| SignalAddress::Workflow {
        workflow: "fix".to_owned(),
        channel,
    };
    put(&bench, "s1", at_channel("5".into()), "1").await;
    let options = WaitOptions {
        channel: Some(serde_json::from_value(json!(5)).unwrap()),
        ..waiting()
    };
    assert_eq!(wait_on_go(&bench, &options).await, None);
    let store = &bench.fixture.store;
    let text = store.wait_at(&at_channel("5".into())).await.unwrap();
    assert!(text.is_none());
    let number = store.wait_at(&at_channel(WrittenText::Number(5.0))).await;
    assert_eq!(number.unwrap().unwrap().name, "go");
}

#[tokio::test]
async fn a_value_a_wait_cannot_read_opens_it_again_under_a_fresh_wake() {
    let bench = Bench::listed().await;
    assert_eq!(wait_on_go(&bench, &waiting()).await, None);
    let store = &bench.fixture.store;
    let bad = json!({ "expired": false, "value": "x" });
    assert!(store.wait_signalled(RUN, "go", &bad, None).await.unwrap());
    bench.engine.wake("go", bad);
    assert_eq!(wait_on_go(&bench, &waiting()).await, None);
    let open = store.wait_at(&at_wait()).await.unwrap().unwrap();
    assert_eq!(open.token, "token of wait/go/again/1");
    let detail = bench.only_step().await.detail.unwrap();
    let said = "It was signalled with a value it cannot read, and waits again: ";
    assert!(detail.starts_with(said), "{detail}");

    let good = json!({ "expired": false, "value": 9 });
    assert!(store.wait_signalled(RUN, "go", &good, None).await.unwrap());
    bench.engine.wake("go/again/1", good);
    assert_eq!(wait_on_go(&bench, &waiting()).await, Some(Some(9)));
    assert_eq!(wait_on_go(&bench, &waiting()).await, Some(Some(9)));
    assert_eq!(
        bench.engine.ran(),
        ["wait/go/open", "wait/go/again/1", "wait/go/close"]
    );
}

#[tokio::test]
async fn a_run_is_titled_and_tagged_in_the_order_its_body_does_it() {
    let bench = Bench::listed().await;
    for _ in 0..2 {
        let run = bench.context();
        let named = bench.engine.pass(async {
            title(&run, &json!("One")).await?;
            title(&run, &json!("Two")).await?;
            tags(&run, &json!(["pr"])).await?;
            tags(&run, &json!(["pr", "backlog", "pr"])).await
        });
        named.await.unwrap().unwrap();
    }
    assert_eq!(
        bench.engine.ran(),
        ["title/0", "title/1", "tags/0", "tags/1"]
    );
    let row = bench.row().await;
    assert_eq!(row.title, "Two");
    assert_eq!(row.tags_json, "[\"pr\",\"backlog\"]");
}

#[tokio::test]
async fn tags_refuses_a_list_with_a_gap_in_it() {
    let bench = Bench::listed().await;
    let run = bench.context();
    for values in [
        json!([null, "pr"]),
        json!("pr"),
        json!(["pr", " "]),
        json!([1]),
    ] {
        assert_eq!(
            message(tags(&run, &values).await),
            "tags takes one list of words, as in tags([\"pr\", \"backlog\"])."
        );
    }
    assert_eq!(
        message(title(&run, &json!({ "name": "x" })).await),
        "title takes only the text, as in title(`Release ${name}`), and no step name."
    );
    assert!(bench.engine.ran().is_empty());
}

type Body = Arc<dyn Fn(u32, RunContext) -> BoxFuture<'static, Result<Value, Cause>> + Send + Sync>;

fn options() -> WorkflowOptions<u32, Value> {
    WorkflowOptions {
        version: 2,
        payload: codec_of(),
        returns: ANY_JSON.clone(),
        resume_after: None,
        pools: None,
        triggers: Vec::new(),
        asks: None,
        on_end: None,
    }
}

fn define(options: WorkflowOptions<u32, Value>, body: Body) -> Arc<WorkflowDefinition<u32, Value>> {
    Arc::new(workflow("fix", options, body).unwrap())
}

fn ending(ended: Result<Value, Cause>) -> Body {
    Arc::new(move |_, _| std::future::ready(ended.clone()).boxed())
}

#[test]
fn a_workflow_is_refused_for_an_option_it_cannot_use() {
    let refused = |options| match workflow("fix", options, ending(Ok(json!(1)))) {
        Ok(_) => panic!("it was not refused"),
        Err(problem) => problem,
    };
    assert_eq!(
        refused(WorkflowOptions {
            resume_after: Some(vec![json!("5 minutes"), json!("later")]),
            pools: None,
            ..options()
        }),
        "workflow(\"fix\")'s resumeAfter cannot read \"later\" as a duration. Write one such as \"5 minutes\"."
    );
    let asks = |asks| {
        refused(WorkflowOptions {
            asks: Some(asks),
            ..options()
        })
    };
    for not_kinds in [json!(["feature"]), json!(null), json!("feature")] {
        assert_eq!(
            asks(not_kinds),
            "workflow(\"fix\")'s asks is each kind with its label, as in asks: { feature: \"Feature wanted?\" }."
        );
    }
    for (kind, unlabelled) in [
        ("feature", json!({ "feature": "" })),
        ("feature", json!({ "feature": " " })),
        ("feature", json!({ "feature": 1 })),
        (" ", json!({ " ": "Feature wanted?" })),
    ] {
        assert_eq!(
            asks(unlabelled),
            format!(
                "workflow(\"fix\")'s asks gives the kind \"{kind}\" no label. Each kind takes one, as in asks: {{ feature: \"Feature wanted?\" }}."
            )
        );
    }
    let hourly = || every(&json!("1 hour")).unwrap();
    let twice = WorkflowOptions {
        version: 1,
        payload: Codec::new(
            |_| Ok(json!({})),
            |_| {
                Err(SchemaError {
                    message: String::new(),
                })
            },
        ),
        returns: ANY_JSON.clone(),
        resume_after: None,
        pools: None,
        triggers: vec![hourly(), hourly()],
        asks: None,
        on_end: None,
    };
    let body = Arc::new(|_, _| std::future::ready(Ok(json!(1))).boxed());
    assert_eq!(
        workflow("fix", twice, body).err().unwrap(),
        "workflow(\"fix\") lists the same schedule twice. List it once."
    );
}

#[test]
fn a_workflow_keeps_its_options_and_rests_longer_after_each_pause() {
    let plain = define(options(), ending(Ok(json!(1))));
    let minutes = |minutes: &[u64]| -> Vec<Duration> {
        (minutes.iter())
            .map(|minutes| Duration::from_secs(minutes * 60))
            .collect()
    };
    assert_eq!(plain.resume_after, minutes(&[5, 20, 80]));
    assert!(plain.asks.is_empty() && plain.triggers.is_empty());
    let kinds = json!({ "review": "Review?", "feature": "Feature wanted?" });
    let own = WorkflowOptions {
        resume_after: Some(vec![json!("1 minute")]),
        pools: None,
        asks: Some(kinds.clone()),
        ..options()
    };
    let own = define(own, ending(Ok(json!(1))));
    assert_eq!(own.resume_after, minutes(&[1]));
    assert_eq!(Value::Object(own.asks.clone()), kinds);
    assert_eq!(own.asks.keys().collect::<Vec<_>>(), ["review", "feature"]);
    assert_eq!(engine_tag(&own.name, own.version), "fix@2");
    // As a stored run has it.
    assert_eq!(engine_tag("fix", 2.0), "fix@2");
    assert_eq!(engine_tag("fix", 1.5), "fix@1.5");
}

fn told(bench: &Bench) -> Arc<Mutex<Vec<String>>> {
    let told: Arc<Mutex<Vec<String>>> = Arc::default();
    let heard = Arc::clone(&told);
    link(bench, move |engine| {
        engine.ended = Arc::new(move |run_id| {
            heard.lock().unwrap().push(run_id);
            std::future::ready(Ok(())).boxed()
        });
    });
    told
}

#[tokio::test]
async fn a_run_is_listed_runs_its_body_and_tells_once_how_it_ended() {
    let bench = Bench::new();
    let told = told(&bench);
    let (code, tries) = answering(vec![Ok(3_u32)]);
    let body: Body = Arc::new(move |payload, run| {
        let code = Arc::clone(&code);
        async move {
            let n = step(&run, "count", returning(), code).await?;
            Ok(json!({ "sum": payload + n }))
        }
        .boxed()
    });
    let definition = define(options(), body);
    for _ in 0..2 {
        let ended = bench.execute(&definition, json!(4)).await.unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(ended).unwrap(),
            json!({ "outcome": "completed", "value": { "sum": 7 } })
        );
    }
    assert_eq!(tries.load(Ordering::SeqCst), 1);
    assert_eq!(
        bench.engine.ran(),
        ["run/begin", "step/count", "run/end", "run/told"]
    );
    assert_eq!(*told.lock().unwrap(), [RUN]);
    let row = bench.row().await;
    assert_eq!((row.status.as_str(), row.version), ("completed", 2.0));
    assert_eq!(row.engine_tag, "fix@2");
    assert_eq!(row.idempotency_key, "k");
    assert_eq!(row.input_json.as_deref(), Some("4"));
    assert_eq!(row.result_json.as_deref(), Some("{\"sum\":7}"));
}

#[tokio::test]
async fn a_run_its_body_ends_is_stopped_or_skipped_with_the_reason() {
    for (cause, status) in [(stop("enough"), "stopped"), (skip("enough"), "skipped")] {
        let bench = Bench::new();
        // With no engine up there is nobody to tell.
        let definition = define(options(), ending(Err(cause)));
        let ended = bench.execute(&definition, json!(4)).await.unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(ended).unwrap(),
            json!({ "outcome": status, "value": null, "reason": "enough" })
        );
        assert_eq!(bench.status().await, some(status, "enough"));
    }
}

#[tokio::test]
async fn a_body_that_breaks_outside_a_step_pauses_its_run_with_the_reason() {
    let broken = async |definition: Arc<WorkflowDefinition<u32, Value>>, input: Value| {
        let bench = Bench::new();
        let said = message(bench.execute(&definition, input).await.unwrap());
        assert_eq!(bench.engine.ran(), ["run/begin"]);
        assert_eq!(bench.status().await, some("paused", &said));
        said
    };
    let twice: Body = Arc::new(|_, run| {
        async move {
            claim(&run, "push", false)?;
            claim(&run, "push", false)?;
            Ok(json!(1))
        }
        .boxed()
    });
    assert_eq!(
        broken(define(options(), twice), json!(4)).await,
        "Two steps in workflow fix are named \"push\". Names are unique in a run."
    );
    let never = define(options(), Arc::new(|_, _| panic!("the body ran")));
    let unread = broken(never, json!("four")).await;
    assert_eq!(unread, "Expected u32");
    let misfit = WorkflowOptions {
        returns: Codec::new(
            |_: &Value| {
                Err(SchemaError {
                    message: "Expected string".to_owned(),
                })
            },
            |value| Ok(value.clone()),
        ),
        ..options()
    };
    assert_eq!(
        broken(define(misfit, ending(Ok(json!(1)))), json!(4)).await,
        "The run's result does not fit its returns: Expected string"
    );
}

#[tokio::test]
async fn a_failed_step_pauses_its_run_once_and_the_body_never_hears_of_it() {
    let bench = Bench::new();
    let (code, _) = answering(vec![Err(failing("offline")), Ok(1_u32)]);
    let body: Body = Arc::new(move |_, run| {
        let code = Arc::clone(&code);
        async move {
            let pushed = step(&run, "push", returning(), code).await;
            Ok(json!(pushed.expect("only a stored result comes back")))
        }
        .boxed()
    });
    let definition = define(options(), body);
    assert!(bench.execute(&definition, json!(4)).await.is_none());
    assert_eq!(bench.status().await, some("paused", "push: offline"));
    assert_eq!(bench.row().await.pauses, 1);
    bench.fixture.store.run_unpaused(RUN, None).await.unwrap();
    let ended = bench.execute(&definition, json!(4)).await.unwrap().unwrap();
    assert_eq!(ended.value, json!(1));
}

#[tokio::test]
async fn on_end_runs_as_a_step_after_the_body_and_is_tried_three_more_times() {
    let bench = Bench::new();
    let told = told(&bench);
    let ends: Arc<Mutex<Vec<(u32, RunEnd)>>> = Arc::default();
    let heard = Arc::clone(&ends);
    let cleaning = WorkflowOptions {
        on_end: Some(Arc::new(move |payload, end, _| {
            let mut ends = heard.lock().unwrap();
            ends.push((payload, end));
            let done = if ends.len() <= 4 {
                Err(failing("still locked"))
            } else {
                Ok(())
            };
            std::future::ready(done).boxed()
        })),
        ..options()
    };
    let definition = define(cleaning, ending(Err(stop("enough"))));
    assert!(bench.execute(&definition, json!(4)).await.is_none());
    assert_eq!(bench.status().await, some("paused", "onEnd: still locked"));
    let rests = [2, 4, 8].map(Duration::from_secs);
    assert_eq!(*bench.rested.lock().unwrap(), rests);
    assert!(told.lock().unwrap().is_empty());

    bench.fixture.store.run_unpaused(RUN, None).await.unwrap();
    for _ in 0..2 {
        let ended = bench.execute(&definition, json!(4)).await.unwrap().unwrap();
        assert!(ended.outcome == EndOutcome::Stopped);
    }
    let end = RunEnd {
        id: RUN.to_owned(),
        outcome: EndOutcome::Stopped,
        reason: Some("enough".to_owned()),
    };
    assert_eq!(*ends.lock().unwrap(), vec![(4, end); 5]);
    assert_eq!(bench.status().await, some("stopped", "enough"));
    assert_eq!(*told.lock().unwrap(), [RUN]);
}

type Started = Arc<Mutex<Vec<(String, Value, StartOptions)>>>;

/// An engine that starts a child without running it.
fn starting(bench: &Bench) -> Started {
    let started = Started::default();
    let heard = Arc::clone(&started);
    link(bench, move |engine| {
        engine.start = Arc::new(move |workflow, input, options| {
            heard
                .lock()
                .unwrap()
                .push((workflow, input.unwrap(), options));
            let child = StartResult {
                run_id: "child-1".to_owned(),
            };
            std::future::ready(Ok(child)).boxed()
        });
    });
    started
}

async fn invoke_child(
    bench: &Bench,
    options: Option<&Value>,
) -> Option<Result<Invoked<u32>, Cause>> {
    let child = workflow(
        "child",
        WorkflowOptions {
            version: 3,
            payload: codec_of::<String>(),
            returns: codec_of::<u32>(),
            resume_after: None,
            pools: None,
            triggers: Vec::new(),
            asks: None,
            on_end: None,
        },
        Arc::new(|_, _| panic!("a child runs by itself")),
    )
    .unwrap();
    let run = bench.context();
    let payload = "main".to_owned();
    let invoked = invoke(&run, "review", &child, &payload, options);
    bench.engine.pass(invoked).await
}

#[tokio::test]
async fn invoke_starts_a_run_of_its_own_once_and_waits_for_how_it_ends() {
    let bench = Bench::listed().await;
    let started = starting(&bench);
    assert!(invoke_child(&bench, None).await.is_none());
    let store = &bench.fixture.store;
    let at = SignalAddress::Run {
        run_id: RUN.to_owned(),
        wait: "review".to_owned(),
    };
    let open = store.wait_at(&at).await.unwrap().unwrap();
    // What `jsonSchemaOf(ChildEnd)` gives in TypeScript, byte for byte.
    assert_eq!(
        open.schema_json,
        r#"{"type":"object","properties":{"outcome":{"type":"string","enum":["completed","stopped","skipped","cancelled"]},"value":{},"reason":{"anyOf":[{"type":"string"},{"type":"null"}]}},"required":["outcome","value"],"additionalProperties":true,"$defs":{}}"#
    );
    let completed = json!({ "outcome": "completed", "value": 7 });
    let woke = json!({ "expired": false, "value": completed });
    bench.engine.wake("review", woke);
    for _ in 0..2 {
        let invoked = invoke_child(&bench, None).await.unwrap().unwrap();
        assert!(invoked == Invoked::Completed { value: 7 });
    }
    let options = StartOptions {
        idempotency_key: "run-1/review".to_owned(),
        parent: Some(crate::workflows::workflows::RunParent {
            run_id: RUN.to_owned(),
            wait: "review".to_owned(),
        }),
        version: Some(3),
    };
    let once = ("child".to_owned(), json!("main"), options);
    assert_eq!(*started.lock().unwrap(), [once]);
}

#[tokio::test]
async fn invoke_pauses_on_a_key_that_is_not_text_instead_of_starting_under_another() {
    let bench = Bench::listed().await;
    let started = starting(&bench);
    let number = json!({ "key": 12 });
    assert!(invoke_child(&bench, Some(&number)).await.is_none());
    assert_eq!(
        bench.status().await,
        some("paused", "review/start: Expected a string")
    );
    assert!(started.lock().unwrap().is_empty());
}

#[tokio::test]
async fn invoke_leaves_a_payload_that_does_not_fit_to_the_engine() {
    let bench = Bench::listed().await;
    let earlier = Arc::new(Mutex::new(true));
    let found = Arc::clone(&earlier);
    link(&bench, move |engine| {
        engine.start = Arc::new(move |_, input, _| {
            let run_id = "earlier".to_owned();
            let started = match input {
                Err(misfit) if !*found.lock().unwrap() => Err(misfit.into()),
                _ => Ok(StartResult { run_id }),
            };
            std::future::ready(started).boxed()
        });
    });
    let misfit = Codec::new(
        |_: &u32| {
            Err(SchemaError {
                message: "Expected a day".to_owned(),
            })
        },
        |_| Ok(1),
    );
    let refusing = WorkflowOptions {
        payload: misfit,
        ..options()
    };
    let child = define(refusing, ending(Ok(json!(1))));
    let null = json!({ "key": null });
    for name in ["first", "second"] {
        let run = bench.context();
        let invoked = bench
            .engine
            .pass(invoke(&run, name, &child, &1, Some(&null)));
        assert!(invoked.await.is_none());
        *earlier.lock().unwrap() = false;
        let status = match name {
            "first" => some("waiting", "first"),
            _ => some(
                "paused",
                "second/start: The payload does not fit workflow fix: Expected a day",
            ),
        };
        assert_eq!(bench.status().await, status);
    }
}

#[tokio::test]
async fn invoke_gives_the_reason_of_a_child_that_did_not_complete() {
    let ended = async |value: Value| {
        let bench = Bench::listed().await;
        let started = starting(&bench);
        bench.engine.wake("review", value);
        let options = json!({ "key": "pr-7" });
        let invoked = invoke_child(&bench, Some(&options)).await.unwrap();
        assert_eq!(started.lock().unwrap()[0].2.idempotency_key, "pr-7");
        invoked
    };
    let child = |end: Value| json!({ "expired": false, "value": end });
    for (end, outcome, reason) in [
        (
            json!({ "outcome": "stopped", "value": null, "reason": "enough" }),
            EndOutcome::Stopped,
            "enough",
        ),
        (
            json!({ "outcome": "cancelled", "value": null }),
            EndOutcome::Cancelled,
            "",
        ),
    ] {
        let reason = reason.to_owned();
        let invoked = ended(child(end)).await.unwrap();
        assert!(invoked == Invoked::Ended { outcome, reason });
    }
    let misfit = ended(child(json!({ "outcome": "completed", "value": "x" }))).await;
    assert_eq!(message(misfit), "review: Expected u32");
    let expired = ended(json!({ "expired": true, "value": null })).await;
    assert_eq!(
        message(expired),
        "review: the wait ended without an outcome"
    );
}

#[tokio::test]
async fn invoke_starts_nothing_under_a_name_already_used_or_an_option_it_does_not_take() {
    let bench = Bench::listed().await;
    let started = starting(&bench);
    let unknown = json!({ "id": "pr-7" });
    let refused = invoke_child(&bench, Some(&unknown)).await.unwrap();
    assert_eq!(
        message(refused),
        "invoke(\"review\") does not take `id`. It takes `key`."
    );
    let child = define(options(), ending(Ok(json!(1))));
    let run = bench.context();
    claim(&run, "review", false).unwrap();
    assert_eq!(
        message(invoke(&run, "review", &child, &1, None).await),
        "Two steps in workflow fix are named \"review\". Names are unique in a run."
    );
    assert!(started.lock().unwrap().is_empty());

    bench.services.link.set_current(None);
    assert!(invoke_child(&bench, None).await.is_none());
    assert_eq!(
        bench.status().await,
        some("paused", "review/start: The workflow engine is not up.")
    );
}

#[tokio::test]
async fn the_engine_watches_a_turn_for_the_run_that_waits_on_it() {
    let bench = Bench::listed().await;
    // Before the engine is up there is nothing to watch with.
    (bench.context().watch_turn)("agent".to_owned())
        .await
        .unwrap();
    let watched: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let heard = Arc::clone(&watched);
    link(&bench, move |engine| {
        engine.watch_turn = Arc::new(move |run_id, wait| {
            heard.lock().unwrap().push((run_id, wait));
            std::future::ready(Ok(())).boxed()
        });
    });
    (bench.context().watch_turn)("agent".to_owned())
        .await
        .unwrap();
    let once = (RUN.to_owned(), "agent".to_owned());
    assert_eq!(*watched.lock().unwrap(), [once]);
}

/// For the tests of what a step's code may use: the services of the step `tell` of a listed run.
pub(in crate::workflows) async fn services_of_a_step() -> (
    InStep,
    KeyValues,
    crate::workflows::step_services::EngineLink,
    Fixture,
) {
    let bench = Bench::listed().await;
    let services = (bench.context().for_step)("tell");
    let Bench {
        fixture,
        services: shared,
        ..
    } = bench;
    (services, shared.key_values, shared.link, fixture)
}
