#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::channel::mpsc;
use ortres_provider::provider_adapter_input::ProviderAdapterV2AppContextEntry;
use pretty_assertions::assert_eq;
use tokio::sync::Notify;

use super::*;
use crate::runtime_request_service::tests::{FakeRuntime, FakeSessions};

const THREAD: &str = "thread:control";
const OLD: &str = "provider-session:old";
const REPLACEMENT: &str = "provider-session:replacement";
const PROVIDER_THREAD: &str = "provider-thread:control";
const TURN: &str = "provider-turn:control";
const ATTEMPT: &str = "run-attempt:control";

#[derive(Default)]
struct Projections {
    context: Mutex<ProjectionProviderControlContext>,
    runs: Vec<Value>,
    reads: AtomicUsize,
}

impl ProviderTurnControlProjections for Projections {
    fn get_provider_control_context<'a>(
        &'a self,
        _thread_id: &'a str,
        target: &'a ProjectionProviderControlTarget,
    ) -> Read<'a, ProjectionProviderControlContext> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let mut context = self.context.lock().unwrap().clone();
        context.attempt = context.attempt.filter(|_| target.attempt_id.is_some());
        Box::pin(async move { Ok(context) })
    }

    fn get_running_turn_context<'a>(&'a self, _thread_id: &'a str) -> Read<'a, RunningTurnContext> {
        let context = self.context.lock().unwrap().clone();
        let running = RunningTurnContext {
            run: context.run,
            provider_thread: context.provider_thread,
            provider_turn: context.provider_turn,
        };
        Box::pin(async move { Ok(running) })
    }

    fn get_thread_records<'a>(
        &'a self,
        _thread_id: &'a str,
        _fields: &'a [ProjectionRecordField],
        _filter: &'a ProjectionRecordFilter,
    ) -> Read<'a, ThreadRecords> {
        let records = ThreadRecords {
            thread: json!({ "activeProviderThreadId": PROVIDER_THREAD }),
            runs: self.runs.clone(),
            provider_threads: (self.context.lock().unwrap().provider_thread.clone())
                .into_iter()
                .collect(),
            ..ThreadRecords::default()
        };
        Box::pin(async move { Ok(records) })
    }
}

impl Projections {
    fn set_status(&self, status: &str) {
        let mut context = self.context.lock().unwrap();
        if let Some(turn) = &mut context.provider_turn {
            turn["status"] = json!(status);
        }
        if let Some(attempt) = &mut context.attempt {
            attempt["status"] = json!(status);
        }
    }
}

#[derive(Default)]
struct Events {
    events: Mutex<Option<mpsc::UnboundedReceiver<StreamEvent>>>,
    followed: Notify,
}

impl ProviderTurnControlEvents for Events {
    fn latest_sequence(&self, _: String) -> BoxFuture<'_, Result<f64, EventSinkStreamError>> {
        Box::pin(async { Ok(7.0) })
    }

    fn stream(
        &self,
        input: StreamInput,
    ) -> BoxStream<'static, Result<StreamEvent, EventSinkStreamError>> {
        assert_eq!(input.after_sequence, Some(7.0));
        let events = self.events.lock().unwrap().take().expect("one follower");
        self.followed.notify_one();
        Box::pin(events.map(Ok))
    }
}

/// Its timers end when the test says so.
#[derive(Default)]
struct Clock {
    elapsed: Arc<Notify>,
    asked: Arc<Mutex<Vec<Duration>>>,
}

impl ProviderSessionClock for Clock {
    fn now(&self) -> i64 {
        0
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        self.asked.lock().unwrap().push(duration);
        let elapsed = Arc::clone(&self.elapsed);
        Box::pin(async move { elapsed.notified().await })
    }
}

struct AppContext(Vec<ProviderAdapterV2AppContextEntry>);

impl RunExecutionMcpAppModelContext for AppContext {
    fn for_provider<'a>(
        &'a self,
        _thread_id: &'a str,
    ) -> BoxFuture<'a, Vec<ProviderAdapterV2AppContextEntry>> {
        let entries = self.0.clone();
        Box::pin(async move { entries })
    }
}

struct Harness {
    projections: Arc<Projections>,
    events: Arc<Events>,
    clock: Arc<Clock>,
    sessions: Arc<FakeSessions>,
    app_context: Vec<ProviderAdapterV2AppContextEntry>,
}

impl Harness {
    fn new(context: ProjectionProviderControlContext, runtime: FakeRuntime) -> Self {
        Self {
            projections: Arc::new(Projections {
                context: Mutex::new(context),
                ..Projections::default()
            }),
            events: Arc::default(),
            clock: Arc::default(),
            sessions: FakeSessions::new(OLD, runtime),
            app_context: Vec::new(),
        }
    }

    fn service(&self) -> ProviderTurnControlServiceV2 {
        layer(ProviderTurnControlServices {
            event_sink: self.events.clone(),
            projections: self.projections.clone(),
            sessions: self.sessions.clone(),
            mcp_app_model_context: Arc::new(AppContext(self.app_context.clone())),
            project_composer_context_for_provider: Arc::new(|text, _| text.to_owned()),
            clock: self.clock.clone(),
        })
    }

    fn runtime(&self) -> &FakeRuntime {
        &self.sessions.runtime
    }
}

fn provider_thread(session: &str) -> Value {
    json!({
        "id": PROVIDER_THREAD,
        "providerSessionId": session,
        "nativeThreadRef": { "driver": "codex", "nativeId": "native-thread", "strength": "strong" },
    })
}

fn turn() -> Value {
    json!({
        "id": TURN,
        "providerThreadId": PROVIDER_THREAD,
        "runAttemptId": ATTEMPT,
        "status": "running",
    })
}

fn context(session: &str) -> ProjectionProviderControlContext {
    ProjectionProviderControlContext {
        provider_thread: Some(provider_thread(session)),
        provider_turn: Some(turn()),
        attempt: Some(json!({ "id": ATTEMPT, "status": "superseded" })),
        message: None,
        run: None,
    }
}

fn steer_context() -> ProjectionProviderControlContext {
    ProjectionProviderControlContext {
        message: Some(json!({
            "id": "message:steer",
            "text": "What did the app report?",
            "attachments": [],
            "createdBy": "agent",
            "creationSource": "mcp",
            "senderThreadId": "thread:steer-sender",
        })),
        run: Some(json!({ "id": "run:steer", "status": "running", "activeAttemptId": ATTEMPT })),
        ..context(OLD)
    }
}

fn interrupt_input() -> ProviderTurnInterruptInput {
    ProviderTurnInterruptInput {
        subagent: None,
        thread_id: THREAD.to_owned(),
        provider_session_id: OLD.to_owned(),
        provider_thread_id: PROVIDER_THREAD.to_owned(),
        provider_turn_id: TURN.to_owned(),
    }
}

fn restart_input(replacement: &str) -> InterruptAndAwaitTerminalInput {
    InterruptAndAwaitTerminalInput {
        thread_id: THREAD.to_owned(),
        provider_session_id: OLD.to_owned(),
        replacement_provider_session_id: Some(replacement.to_owned()),
        provider_thread_id: PROVIDER_THREAD.to_owned(),
        provider_turn_id: TURN.to_owned(),
        interrupted_attempt_id: ATTEMPT.to_owned(),
    }
}

fn steer_input() -> ProviderTurnSteerInput {
    ProviderTurnSteerInput {
        thread_id: THREAD.to_owned(),
        provider_session_id: OLD.to_owned(),
        provider_thread_id: PROVIDER_THREAD.to_owned(),
        provider_turn_id: TURN.to_owned(),
        message_id: "message:steer".to_owned(),
        model_selection: None,
    }
}

/// A runtime whose interrupt ends the turn, as ingestion would.
fn ending_runtime(projections: Arc<Mutex<Option<Arc<Projections>>>>) -> FakeRuntime {
    FakeRuntime {
        on_interrupt: Some(Box::new(move |_| {
            let projections = projections.lock().unwrap().clone();
            Box::pin(async move {
                if let Some(projections) = projections {
                    projections.set_status("interrupted");
                }
                Ok(())
            })
        })),
        ..FakeRuntime::default()
    }
}

#[tokio::test]
async fn interrupts_the_historical_session_only_for_the_exact_committed_restart_replacement() {
    let slot: Arc<Mutex<Option<Arc<Projections>>>> = Arc::default();
    let harness = Harness::new(context(REPLACEMENT), ending_runtime(slot.clone()));
    *slot.lock().unwrap() = Some(harness.projections.clone());
    let control = harness.service();

    let ordinary = control.interrupt(interrupt_input()).await.unwrap_err();
    assert_eq!(ordinary.operation.as_str(), "interrupt");
    let unrelated = control
        .interrupt_and_await_terminal(restart_input("provider-session:unrelated"))
        .await
        .unwrap_err();
    assert_eq!(
        unrelated.cause,
        Some(RunExecutionCause(json!(
            "The recorded provider execution target is no longer valid."
        )))
    );
    assert!(harness.runtime().interrupted.lock().unwrap().is_empty());

    control
        .interrupt_and_await_terminal(restart_input(REPLACEMENT))
        .await
        .unwrap();
    let interrupted = harness.runtime().interrupted.lock().unwrap().clone();
    assert_eq!(
        interrupted,
        [ProviderAdapterV2InterruptInput {
            provider_thread: provider_thread(OLD),
            provider_turn_id: TURN.to_owned(),
            request_runtime_restart: None,
        }]
    );
}

#[tokio::test]
async fn steers_a_running_turn_with_its_sender_and_the_thread_s_mcp_app_model_context() {
    let mut harness = Harness::new(steer_context(), FakeRuntime::default());
    harness.app_context = vec![ProviderAdapterV2AppContextEntry {
        key: "mcp_app_turn-item_call-1".to_owned(),
        text: "Pressed: blue".to_owned(),
        trusted: None,
    }];
    harness.service().steer(steer_input()).await.unwrap();

    let steered = harness.runtime().steered.lock().unwrap().clone();
    assert_eq!(steered.len(), 1);
    assert_eq!(
        steered[0].message.text,
        "[Ortres: the agent in Ortres thread \"thread:steer-sender\" sent this message, not the user.]\n\nWhat did the app report?"
    );
    assert_eq!(steered[0].app_context, Some(harness.app_context.clone()));
    assert_eq!(steered[0].run_id, "run:steer");
}

#[tokio::test]
async fn says_whether_a_refused_or_late_steer_found_the_turn_completed() {
    let declined = || ProviderAdapterV2Error::SteerDeclined {
        driver: "codex".to_owned(),
        provider_thread_id: PROVIDER_THREAD.to_owned(),
        provider_turn_id: TURN.to_owned(),
    };
    let runtime = FakeRuntime {
        on_steer: Some(Box::new(move |_| {
            let error = declined();
            Box::pin(async move { Err(error) })
        })),
        ..FakeRuntime::default()
    };
    let harness = Harness::new(steer_context(), runtime);
    let error = harness.service().steer(steer_input()).await.unwrap_err();
    assert_eq!(
        (error.steer_declined, error.turn_completed),
        (Some(true), None)
    );

    let slot: Arc<Mutex<Option<Arc<Projections>>>> = Arc::default();
    let ends = slot.clone();
    let runtime = FakeRuntime {
        on_steer: Some(Box::new(move |_| {
            let projections = ends.lock().unwrap().clone().unwrap();
            Box::pin(async move {
                projections.set_status("completed");
                Err(ProviderAdapterV2Error::SessionStopped {
                    driver: "codex".to_owned(),
                })
            })
        })),
        ..FakeRuntime::default()
    };
    let harness = Harness::new(steer_context(), runtime);
    *slot.lock().unwrap() = Some(harness.projections.clone());
    let error = harness.service().steer(steer_input()).await.unwrap_err();
    assert_eq!(
        (error.steer_declined, error.turn_completed),
        (None, Some(true))
    );

    // The turn ended and its run moved on: nothing reaches the provider.
    let mut ended = steer_context();
    ended.run = None;
    ended.provider_turn.as_mut().unwrap()["status"] = json!("interrupted");
    let harness = Harness::new(ended, FakeRuntime::default());
    let error = harness.service().steer(steer_input()).await.unwrap_err();
    assert_eq!(error.turn_completed, Some(false));
    assert!(harness.runtime().steered.lock().unwrap().is_empty());
}

#[tokio::test]
async fn steers_a_delegated_completion_only_while_its_parent_run_waits_for_it() {
    let mut context = steer_context();
    context.message.as_mut().unwrap()["delegatedCompletion"] =
        json!({ "parentRunId": "run:parent", "generation": 2 });
    let cohort = |disposition: &str, message_id: &str, generation: u64, tasks: Value| {
        json!({
            "id": "run:parent",
            "delegatedCompletion": {
                "disposition": disposition,
                "delivery": {
                    "messageId": message_id,
                    "generation": generation,
                    "taskIds": tasks,
                },
            },
        })
    };
    let current = cohort("open", "message:steer", 2, json!(["task"]));
    for (run, sent) in [
        (current, 1),
        (cohort("closed", "message:steer", 2, json!(["task"])), 0),
        (cohort("open", "message:other", 2, json!(["task"])), 0),
        (cohort("open", "message:steer", 1, json!(["task"])), 0),
        (cohort("open", "message:steer", 2, json!([])), 0),
    ] {
        let mut harness = Harness::new(context.clone(), FakeRuntime::default());
        harness.projections = Arc::new(Projections {
            context: Mutex::new(context.clone()),
            runs: vec![run.clone()],
            ..Projections::default()
        });
        harness.service().steer(steer_input()).await.unwrap();
        assert_eq!(
            harness.runtime().steered.lock().unwrap().len(),
            sent,
            "{run}"
        );
    }
}

#[tokio::test]
async fn an_interrupt_waits_for_the_turn_and_attempt_to_settle() {
    let harness = Harness::new(context(OLD), FakeRuntime::default());
    harness.projections.context.lock().unwrap().attempt =
        Some(json!({ "id": ATTEMPT, "status": "running" }));
    let (sender, receiver) = mpsc::unbounded();
    *harness.events.events.lock().unwrap() = Some(receiver);
    let control = harness.service();
    let mut interrupt = Box::pin(control.interrupt(interrupt_input()));
    tokio::select! {
        _ = &mut interrupt => panic!("the turn is still running"),
        () = harness.events.followed.notified() => {}
    }
    let event = |kind: &str| Arc::new(json!({ "event": { "type": kind } }));
    harness.projections.set_status("interrupted");
    // Another event does not make it read again.
    sender.unbounded_send(event("node.updated")).unwrap();
    assert!(futures::poll!(interrupt.as_mut()).is_pending());
    sender.unbounded_send(event("run-attempt.updated")).unwrap();
    // Polled rather than awaited: a service that missed the event would wait for ever.
    assert!(matches!(
        futures::poll!(interrupt.as_mut()),
        std::task::Poll::Ready(Ok(None))
    ));
    assert_eq!(
        harness.runtime().interrupted.lock().unwrap()[0].request_runtime_restart,
        Some(true)
    );
}

#[tokio::test]
async fn an_interrupt_stops_waiting_after_two_seconds() {
    let harness = Harness::new(context(OLD), FakeRuntime::default());
    let (_sender, receiver) = mpsc::unbounded();
    *harness.events.events.lock().unwrap() = Some(receiver);
    let control = harness.service();
    let mut interrupt = Box::pin(control.interrupt(interrupt_input()));
    tokio::select! {
        _ = &mut interrupt => panic!("the turn is still running"),
        () = harness.events.followed.notified() => {}
    }
    harness.clock.elapsed.notify_one();
    assert!(matches!(
        futures::poll!(interrupt.as_mut()),
        std::task::Poll::Ready(Ok(None))
    ));
    assert_eq!(
        *harness.clock.asked.lock().unwrap(),
        [Duration::from_secs(2)]
    );
}

#[tokio::test]
async fn a_provider_that_never_confirms_the_stop_is_unresponsive() {
    let runtime = FakeRuntime {
        on_interrupt: Some(Box::new(|_| {
            Box::pin(async {
                Err(ProviderAdapterV2Error::InterruptTimeout {
                    driver: "codex".to_owned(),
                    provider_thread_id: PROVIDER_THREAD.to_owned(),
                    provider_turn_id: TURN.to_owned(),
                    timeout_ms: 15_000.0,
                })
            })
        })),
        ..FakeRuntime::default()
    };
    let harness = Harness::new(context(OLD), runtime);
    let error = harness
        .service()
        .interrupt(interrupt_input())
        .await
        .unwrap_err();
    assert_eq!(error.unresponsive, Some(true));
}

#[tokio::test]
async fn a_released_session_counts_as_stopped_except_for_a_subagent() {
    let mut harness = Harness::new(context(OLD), FakeRuntime::default());
    harness.sessions = FakeSessions::new("another", FakeRuntime::default());
    let control = harness.service();
    assert_eq!(control.interrupt(interrupt_input()).await.unwrap(), None);
    control
        .interrupt_and_await_terminal(restart_input(REPLACEMENT))
        .await
        .unwrap();
    let error = control
        .interrupt(ProviderTurnInterruptInput {
            subagent: Some(InterruptSubagent {
                id: "node".to_owned(),
                native_task_id: "task".to_owned(),
                requested_at: None,
            }),
            ..interrupt_input()
        })
        .await
        .unwrap_err();
    assert_eq!(
        error.cause,
        Some(RunExecutionCause(json!(
            "No live provider session can confirm this subagent's outcome."
        )))
    );
    let mut steerable = steer_context();
    steerable.provider_thread = Some(provider_thread(OLD));
    harness.projections = Arc::new(Projections {
        context: Mutex::new(steerable),
        ..Projections::default()
    });
    let error = harness.service().steer(steer_input()).await.unwrap_err();
    assert_eq!(
        error.cause,
        Some(RunExecutionCause(json!(format!(
            "Provider session {OLD} is not active."
        ))))
    );
}

#[tokio::test(start_paused = true)]
async fn a_restart_gives_up_on_a_turn_that_never_ends() {
    let harness = Harness::new(context(OLD), FakeRuntime::default());
    let error = harness
        .service()
        .interrupt_and_await_terminal(restart_input(REPLACEMENT))
        .await
        .unwrap_err();
    assert_eq!(
        error.cause,
        Some(RunExecutionCause(json!(format!(
            "Provider turn {TURN} did not terminalize before restart."
        ))))
    );
    // One read to load the target, then one per try.
    assert_eq!(harness.projections.reads.load(Ordering::SeqCst), 1_001);
}

#[tokio::test]
async fn passes_model_and_title_changes_only_to_the_live_session_they_name() {
    let harness = Harness::new(context(OLD), FakeRuntime::default());
    let control = harness.service();
    let selection = ApplyModelSelectionInput {
        thread_id: THREAD.to_owned(),
        provider_session_id: OLD.to_owned(),
        provider_thread_id: PROVIDER_THREAD.to_owned(),
        model_selection: ModelSelection {
            instance_id: "codex".to_owned(),
            model: "gpt-5.4".to_owned(),
            options: None,
        },
    };
    control
        .apply_model_selection(ApplyModelSelectionInput {
            provider_session_id: REPLACEMENT.to_owned(),
            ..selection.clone()
        })
        .await
        .unwrap();
    assert!(harness.runtime().selections.lock().unwrap().is_empty());
    control.apply_model_selection(selection).await.unwrap();
    assert_eq!(harness.runtime().selections.lock().unwrap().len(), 1);
    control
        .apply_thread_title(ApplyThreadTitleInput {
            thread_id: THREAD.to_owned(),
            title: "Renamed".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(harness.runtime().titles.lock().unwrap()[0].title, "Renamed");
}

#[tokio::test(start_paused = true)]
async fn a_restart_waits_for_a_turn_that_ends_well_after_the_stop() {
    let slot: Arc<Mutex<Option<Arc<Projections>>>> = Arc::default();
    let ingest = slot.clone();
    let runtime = FakeRuntime {
        on_interrupt: Some(Box::new(move |_| {
            let projections = ingest.lock().unwrap().clone().unwrap();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(200)).await;
                projections.set_status("interrupted");
            });
            Box::pin(async { Ok(()) })
        })),
        ..FakeRuntime::default()
    };
    let harness = Harness::new(context(OLD), runtime);
    *slot.lock().unwrap() = Some(harness.projections.clone());
    harness
        .service()
        .interrupt_and_await_terminal(restart_input(REPLACEMENT))
        .await
        .unwrap();
}
