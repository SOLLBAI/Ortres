#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::StreamExt;
use ortres_orchestration::run_output::OutputRejection;
use serde_json::json;
use tokio::sync::watch;

use super::*;
use crate::scheduled_tasks::schedule::ScheduledTaskSchedule;
use crate::workflows::run_references::StepReferences;
use crate::workflows::step_services::InStep;
use crate::workflows::triggers::{ScheduleTrigger, Trigger, WebhookTrigger};
use crate::workflows::workflow::ask_kinds::{
    Invoked, RunEnd, WorkflowDefinition, WorkflowOptions, invoke, workflow,
};
use crate::workflows::workflow::sleep::{WaitOptions, sleep, wait_as};
use crate::workflows::workflow::{ANY_JSON, EndOutcome, RunContext, StepCode, StepOptions, step};
use crate::workflows::workflow_agents::{
    AgentLaunch, AgentModel, AgentResult, AgentTurn, WorkflowAgentError,
};
use crate::workflows::workflow_store::tests::Fixture;
use crate::workflows::workflows::{
    Delivery, RunPredicate, SignalAddress, SignalOptions, SignalOutcome, hook_id,
};

type Def = Arc<WorkflowDefinition<Value, Value>>;
type Running = (Arc<dyn RunningEngine>, Arc<dyn WorkflowsService>);

pub(crate) struct Agents {
    /// What every turn ends with, once there is something.
    pub(crate) answer: watch::Sender<Option<Result<AgentResult, WorkflowAgentError>>>,
    pub(crate) interrupted: Mutex<Vec<String>>,
    pub(crate) interrupt_failures: AtomicUsize,
}

impl WorkflowAgents for Agents {
    fn start<'a>(
        &'a self,
        _key: &'a str,
        _run_id: &'a str,
        _workflow: &'a str,
        _step: &'a str,
        _title: &'a str,
        _prompt: &'a str,
        _output_schema: Option<&'a Value>,
        _model: Option<&'a AgentModel>,
        _project: Option<&'a str>,
        _environment: Option<&'a str>,
        _thread: Option<&'a str>,
        _issue: Option<&'a Value>,
        _launch: Option<&'a AgentLaunch>,
    ) -> BoxFuture<'a, Result<AgentTurn, WorkflowAgentError>> {
        let error = WorkflowAgentError {
            reason: "not started here".to_owned(),
        };
        std::future::ready(Err(error)).boxed()
    }

    fn result<'a>(
        &'a self,
        _turn: &'a AgentTurn,
        _quiet_ms: Option<f64>,
        _references: Option<&'a StepReferences>,
    ) -> BoxFuture<'a, Result<AgentResult, WorkflowAgentError>> {
        let mut answer = self.answer.subscribe();
        async move {
            let got = answer
                .wait_for(Option::is_some)
                .await
                .expect("open")
                .clone();
            got.expect("answered")
        }
        .boxed()
    }

    fn interrupt<'a>(
        &'a self,
        thread_id: &'a str,
        _environment: Option<&'a str>,
        _turn_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<String, WorkflowAgentError>> {
        if self
            .interrupt_failures
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                (left > 0).then(|| left - 1)
            })
            .is_ok()
        {
            return std::future::ready(Err(WorkflowAgentError {
                reason: "the link is down".to_owned(),
            }))
            .boxed();
        }
        self.interrupted.lock().unwrap().push(thread_id.to_owned());
        std::future::ready(Ok("stopped".to_owned())).boxed()
    }
}

pub(crate) struct Schemas;

impl OutputSchemas for Schemas {
    fn compile(&self, _schema: &Value) -> bool {
        true
    }

    fn check_output(&self, _schema: &Value, json: &str) -> Result<Value, OutputRejection> {
        serde_json::from_str(json).map_err(|error| OutputRejection {
            problem: error.to_string(),
            cause: None,
        })
    }
}

/// One database, and a clock that only the test moves.
struct Rig {
    fixture: Fixture,
    moved: Arc<watch::Sender<()>>,
    agents: Arc<Agents>,
}

impl Rig {
    fn new() -> Self {
        Self {
            fixture: Fixture::new(),
            moved: Arc::new(watch::Sender::new(())),
            agents: Arc::new(Agents {
                answer: watch::Sender::new(None),
                interrupted: Mutex::default(),
                interrupt_failures: AtomicUsize::new(0),
            }),
        }
    }

    fn options(&self) -> EngineOptions {
        let clock: Clock = {
            let now = Arc::clone(&self.fixture.now);
            Arc::new(move || now.load(Ordering::SeqCst))
        };
        let sleep: Sleep = {
            let (now, moved) = (Arc::clone(&self.fixture.now), Arc::clone(&self.moved));
            Arc::new(move |duration: Duration| {
                let now = Arc::clone(&now);
                let mut moved = moved.subscribe();
                let until =
                    now.load(Ordering::SeqCst) + i64::try_from(duration.as_millis()).unwrap();
                async move {
                    // The engine's short looks and settles only give others their turn.
                    if duration < Duration::from_secs(1) {
                        tokio::task::yield_now().await;
                        return;
                    }
                    while now.load(Ordering::SeqCst) < until {
                        if moved.changed().await.is_err() {
                            std::future::pending::<()>().await;
                        }
                    }
                }
                .boxed()
            })
        };
        EngineOptions {
            sql: self.fixture.sql.clone(),
            clock,
            sleep,
            zone: TimeZone::UTC,
            hub: None,
            forge: None,
            agents: Arc::clone(&self.agents) as Arc<dyn WorkflowAgents>,
            schemas: Arc::new(Schemas),
            skipped_runs_kept: None,
        }
    }

    async fn build(&self, definitions: Vec<Def>) -> Running {
        let engine = layer(self.options());
        let running = Engine::build(&engine, definitions, None).await.unwrap();
        let service = running.service();
        (running, service)
    }

    fn advance(&self, duration: Duration) {
        self.fixture
            .adjust(i64::try_from(duration.as_millis()).unwrap());
        self.moved.send_replace(());
    }

    async fn journal_rows(&self) -> i64 {
        self.fixture
            .sql
            .run(|connection| {
                connection.query_row("SELECT COUNT(*) FROM workflow_engine_journal", [], |row| {
                    row.get(0)
                })
            })
            .await
            .unwrap()
    }
}

/// Lets every task of the engine go as far as it can.
async fn spin() {
    for _ in 0..500 {
        tokio::task::yield_now().await;
    }
}

fn status_is(status: &'static str) -> RunPredicate {
    Arc::new(move |run: &Value| run["status"] == status)
}

async fn reached(service: &Arc<dyn WorkflowsService>, run_id: &str, status: &'static str) -> Value {
    service.wait_for(run_id, status_is(status)).await.unwrap()
}

fn keyed(key: &str) -> StartOptions {
    StartOptions {
        idempotency_key: key.to_owned(),
        parent: None,
        version: None,
    }
}

async fn started(service: &Arc<dyn WorkflowsService>, name: &str, key: &str) -> String {
    let started = service.start(name, json!({}), keyed(key)).await;
    started.unwrap().run_id
}

fn definition<F, Fut>(name: &str, body: F) -> WorkflowDefinition<Value, Value>
where
    F: Fn(RunContext) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value, Cause>> + Send + 'static,
{
    let options = WorkflowOptions {
        version: 1,
        payload: ANY_JSON.clone(),
        returns: ANY_JSON.clone(),
        resume_after: Some(Vec::new()),
        pools: None,
        triggers: Vec::new(),
        asks: None,
        on_end: None,
    };
    let body = Arc::new(move |_: Value, run: RunContext| body(run).boxed());
    workflow(name, options, body).unwrap()
}

fn returning() -> StepOptions<Value> {
    StepOptions {
        returns: ANY_JSON.clone(),
        retry: None,
        pool: None,
    }
}

/// A step that counts its tries and ends once the gate is open.
fn gated(tries: &Arc<AtomicUsize>, open: &Arc<watch::Sender<bool>>) -> StepCode<Value> {
    let (tries, open) = (Arc::clone(tries), Arc::clone(open));
    Arc::new(move |_: InStep| {
        tries.fetch_add(1, Ordering::SeqCst);
        let mut open = open.subscribe();
        async move {
            let _ = open.wait_for(|open| *open).await;
            Ok::<Value, Cause>(json!("done"))
        }
        .boxed()
    })
}

/// A step whose first `failures` tries fail.
fn failing(tries: &Arc<AtomicUsize>, failures: usize) -> StepCode<Value> {
    let tries = Arc::clone(tries);
    Arc::new(move |_: InStep| {
        let answer = if tries.fetch_add(1, Ordering::SeqCst) < failures {
            Err(Cause::Fail(json!({ "message": "offline" })))
        } else {
            Ok(json!(1))
        };
        std::future::ready(answer).boxed()
    })
}

fn gate(open: bool) -> Arc<watch::Sender<bool>> {
    Arc::new(watch::Sender::new(open))
}

fn counter() -> Arc<AtomicUsize> {
    Arc::new(AtomicUsize::new(0))
}

fn count(counter: &Arc<AtomicUsize>) -> usize {
    counter.load(Ordering::SeqCst)
}

fn one_step(name: &str, code: StepCode<Value>) -> WorkflowDefinition<Value, Value> {
    definition(name, move |run: RunContext| {
        let code = Arc::clone(&code);
        async move { step(&run, "work", returning(), code).await }
    })
}

/// A wait named `go`, after the step `before` when there is one.
fn waiting(
    name: &str,
    before: Option<StepCode<Value>>,
    kind: &'static str,
    watched: Option<Value>,
) -> Def {
    Arc::new(definition(name, move |run: RunContext| {
        let (before, watched) = (before.clone(), watched.clone());
        async move {
            if let Some(code) = before {
                step(&run, "before", returning(), code).await?;
            }
            let options = WaitOptions {
                returns: ANY_JSON.clone(),
                schema: json!({}),
                timeout: None,
                channel: None,
                request: Some(json!({})),
                watch: watched,
            };
            let value = wait_as(&run, kind, "go", &options).await?;
            Ok::<Value, Cause>(value.unwrap_or(Value::Null))
        }
    }))
}

/// A run that invokes `child` and returns what it returned.
fn invoking(name: &str, child: Def, options: Option<Value>) -> Def {
    Arc::new(definition(name, move |run: RunContext| {
        let (child, options) = (Arc::clone(&child), options.clone());
        async move {
            let invoked = invoke(&run, "sub", &child, &json!({}), options.as_ref()).await?;
            Ok::<Value, Cause>(match invoked {
                Invoked::Completed { value } => value,
                Invoked::Ended { .. } => Value::Null,
            })
        }
    }))
}

fn at_run(run_id: &str, wait: &str) -> SignalAddress {
    SignalAddress::Run {
        run_id: run_id.to_owned(),
        wait: wait.to_owned(),
    }
}

fn signal_id(id: &str) -> SignalOptions {
    SignalOptions {
        id: id.to_owned(),
        ttl: None,
    }
}

/// Closes over a step that does not end, which `close` waits fifteen seconds for.
async fn close_past_the_step(rig: &Rig, engine: Arc<dyn RunningEngine>) {
    let closing = tokio::spawn(engine.close());
    spin().await;
    rig.advance(Duration::from_secs(14));
    spin().await;
    assert!(!closing.is_finished());
    rig.advance(Duration::from_secs(1));
    closing.await.unwrap();
}

#[tokio::test]
async fn a_reload_in_the_middle_of_a_step_runs_it_once() {
    let rig = Rig::new();
    let tries = counter();
    let open = gate(false);
    let flow: Def = Arc::new(one_step("w", gated(&tries, &open)));
    let (engine, service) = rig.build(vec![Arc::clone(&flow)]).await;
    let id = started(&service, "w", "k").await;
    spin().await;
    let closing = tokio::spawn(engine.close());
    spin().await;
    assert!(!closing.is_finished());
    open.send_replace(true);
    closing.await.unwrap();

    let (_engine, service) = rig.build(vec![flow]).await;
    reached(&service, &id, "completed").await;
    assert_eq!(count(&tries), 1);
}

/// A run another engine started and that did no step: only its row.
async fn row_only(rig: &Rig, key: &str) -> String {
    let run_id = execution_id("w@1", key);
    let row = workflow_store::RunStarted {
        run_id: run_id.clone(),
        workflow: "w".to_owned(),
        version: 1.0,
        engine_tag: "w@1".to_owned(),
        idempotency_key: key.to_owned(),
        input: json!({}),
        parent: None,
    };
    rig.fixture.store.run_started(&row).await.unwrap();
    run_id
}

#[tokio::test]
async fn a_run_of_another_engine_that_did_no_step_is_run_here() {
    let rig = Rig::new();
    let going = row_only(&rig, "going").await;
    let paused = row_only(&rig, "paused").await;
    let store = &rig.fixture.store;
    store.run_paused(&paused, "stopped", None).await.unwrap();
    let tries = counter();
    let flow: Def = Arc::new(one_step("w", failing(&tries, 0)));
    let (_engine, service) = rig.build(vec![flow]).await;
    reached(&service, &going, "completed").await;
    assert_eq!(count(&tries), 1);

    service.resume(&paused).await.unwrap();
    reached(&service, &paused, "completed").await;
    assert_eq!(count(&tries), 2);
}

#[tokio::test]
async fn a_recorded_step_never_runs_again_and_a_half_done_one_does() {
    let rig = Rig::new();
    let (done, half) = (counter(), counter());
    let open = gate(false);
    let first = gated(&done, &gate(true));
    let second = gated(&half, &open);
    let flow: Def = Arc::new(definition("w", move |run: RunContext| {
        let (first, second) = (Arc::clone(&first), Arc::clone(&second));
        async move {
            step(&run, "first", returning(), first).await?;
            step(&run, "second", returning(), second).await
        }
    }));
    let (engine, service) = rig.build(vec![Arc::clone(&flow)]).await;
    let id = started(&service, "w", "k").await;
    spin().await;
    assert_eq!(count(&half), 1);
    close_past_the_step(&rig, engine).await;

    let (_engine, service) = rig.build(vec![flow]).await;
    spin().await;
    open.send_replace(true);
    reached(&service, &id, "completed").await;
    assert_eq!(count(&done), 1);
    assert_eq!(count(&half), 2);
}

#[tokio::test]
async fn close_and_drop_wait_for_nothing_write_nothing_and_cancel_no_run() {
    for dropped in [false, true] {
        let rig = Rig::new();
        let tries = counter();
        let open = gate(false);
        let flow: Def = Arc::new(one_step("w", gated(&tries, &open)));
        let (engine, service) = rig.build(vec![flow]).await;
        let id = started(&service, "w", "k").await;
        spin().await;
        let waiter = {
            let (service, id) = (Arc::clone(&service), id.clone());
            tokio::spawn(async move { service.wait_for(&id, status_is("completed")).await })
        };
        spin().await;
        let rows = rig.journal_rows().await;
        if dropped {
            drop(engine);
        } else {
            close_past_the_step(&rig, engine).await;
        }
        open.send_replace(true);
        spin().await;

        let run = rig.fixture.store.run(&id).await.unwrap().unwrap();
        assert_eq!(run.status, "running");
        assert!(run.ended_at.is_none());
        let steps = rig.fixture.store.steps(&id).await.unwrap();
        assert_eq!(steps[0].status, "running");
        assert_eq!(rig.journal_rows().await, rows);
        assert!(!waiter.is_finished());
        assert!(service.start("w", json!({}), keyed("late")).await.is_err());
        let late = rig.fixture.store.run_by_key("w", "late").await.unwrap();
        assert!(late.is_none());
        waiter.abort();
    }
}

#[tokio::test]
async fn a_failed_step_runs_again_only_once_resumed() {
    let rig = Rig::new();
    let tries = counter();
    let flow: Def = Arc::new(one_step("w", failing(&tries, 1)));
    let (engine, service) = rig.build(vec![Arc::clone(&flow)]).await;
    let id = started(&service, "w", "k").await;
    reached(&service, &id, "paused").await;
    spin().await;
    engine.close().await;

    let (_engine, service) = rig.build(vec![flow]).await;
    let signalled = service.signal(at_run(&id, "x"), json!(1), signal_id("s1"));
    signalled.await.unwrap();
    service.sweep().await.unwrap();
    spin().await;
    assert_eq!(count(&tries), 1);

    service.resume(&id).await.unwrap();
    reached(&service, &id, "completed").await;
    assert_eq!(count(&tries), 2);
}

#[tokio::test]
async fn the_sweep_resumes_a_paused_run_once_resume_after_has_passed() {
    let rig = Rig::new();
    let tries = counter();
    let mut flow = one_step("w", failing(&tries, 1));
    flow.resume_after = vec![Duration::from_secs(300)];
    let (_engine, service) = rig.build(vec![Arc::new(flow)]).await;
    let id = started(&service, "w", "k").await;
    reached(&service, &id, "paused").await;
    spin().await;
    service.sweep().await.unwrap();
    spin().await;
    assert_eq!(count(&tries), 1);

    rig.advance(Duration::from_secs(300));
    service.sweep().await.unwrap();
    reached(&service, &id, "completed").await;
    assert_eq!(count(&tries), 2);
}

#[tokio::test]
async fn of_two_answers_at_once_the_first_wins() {
    let rig = Rig::new();
    let (_engine, service) = rig.build(vec![waiting("w", None, "ask", None)]).await;
    let id = started(&service, "w", "k").await;
    reached(&service, &id, "waiting").await;
    spin().await;
    let (first, second) = tokio::join!(
        service.answer(&id, "go", json!("first")),
        service.answer(&id, "go", json!("second")),
    );
    first.unwrap();
    second.unwrap();
    let run = reached(&service, &id, "completed").await;
    assert_eq!(run["result"], json!("first"));
}

#[tokio::test]
async fn pooled_steps_of_two_runs_take_turns_in_a_pool_of_one() {
    let rig = Rig::new();
    let tries = Arc::new(AtomicUsize::new(0));
    let open = gate(false);
    let (flow_tries, flow_gate) = (Arc::clone(&tries), Arc::clone(&open));
    let options = WorkflowOptions {
        version: 1,
        payload: ANY_JSON.clone(),
        returns: ANY_JSON.clone(),
        resume_after: Some(Vec::new()),
        pools: Some(json!({ "one": 1 })),
        triggers: Vec::new(),
        asks: None,
        on_end: None,
    };
    let body = Arc::new(move |_: Value, run: RunContext| {
        let (tries, open) = (Arc::clone(&flow_tries), Arc::clone(&flow_gate));
        async move {
            let code: StepCode<Value> = Arc::new(move |_: InStep| {
                let first = tries.fetch_add(1, Ordering::SeqCst) == 0;
                let mut open = open.subscribe();
                async move {
                    if first {
                        let _ = open.wait_for(|open| *open).await;
                    }
                    Ok::<Value, Cause>(json!("done"))
                }
                .boxed()
            });
            step(
                &run,
                "work",
                StepOptions {
                    returns: ANY_JSON.clone(),
                    retry: None,
                    pool: Some("one".to_owned()),
                },
                code,
            )
            .await
        }
        .boxed()
    });
    let pooled: Def = Arc::new(workflow("pooled", options, body).unwrap());
    let (_engine, service) = rig.build(vec![pooled]).await;
    let first = started(&service, "pooled", "first").await;
    spin().await;
    assert_eq!(count(&tries), 1);
    let second = started(&service, "pooled", "second").await;
    let waiting = reached(&service, &second, "waiting").await;
    assert!(
        waiting["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("pool \"one\""),
        "{waiting}"
    );
    spin().await;
    assert_eq!(count(&tries), 1);

    open.send_replace(true);
    reached(&service, &first, "completed").await;
    reached(&service, &second, "completed").await;
    assert_eq!(count(&tries), 2);
}

#[tokio::test]
async fn cancelling_a_step_waiting_for_a_pool_slot_leaves_the_queue() {
    let rig = Rig::new();
    let tries = Arc::new(AtomicUsize::new(0));
    let open = gate(false);
    let (flow_tries, flow_gate) = (Arc::clone(&tries), Arc::clone(&open));
    let options = WorkflowOptions {
        version: 1,
        payload: ANY_JSON.clone(),
        returns: ANY_JSON.clone(),
        resume_after: Some(Vec::new()),
        pools: Some(json!({ "one": 1 })),
        triggers: Vec::new(),
        asks: None,
        on_end: None,
    };
    let body = Arc::new(move |_: Value, run: RunContext| {
        let (tries, open) = (Arc::clone(&flow_tries), Arc::clone(&flow_gate));
        async move {
            let code: StepCode<Value> = Arc::new(move |_: InStep| {
                let first = tries.fetch_add(1, Ordering::SeqCst) == 0;
                let mut open = open.subscribe();
                async move {
                    if first {
                        let _ = open.wait_for(|open| *open).await;
                    }
                    Ok::<Value, Cause>(json!("done"))
                }
                .boxed()
            });
            step(
                &run,
                "work",
                StepOptions {
                    returns: ANY_JSON.clone(),
                    retry: None,
                    pool: Some("one".to_owned()),
                },
                code,
            )
            .await
        }
        .boxed()
    });
    let pooled: Def = Arc::new(workflow("pooled", options, body).unwrap());
    let (_engine, service) = rig.build(vec![pooled]).await;
    let first = started(&service, "pooled", "first").await;
    spin().await;
    let second = started(&service, "pooled", "second").await;
    reached(&service, &second, "waiting").await;
    spin().await;
    assert_eq!(count(&tries), 1);

    service.cancel(&second, Some("no")).await.unwrap();
    reached(&service, &second, "cancelled").await;
    // Cancelling the waiter takes nothing from the holder and leaves no waiter in the queue.
    let third = started(&service, "pooled", "third").await;
    reached(&service, &third, "waiting").await;
    spin().await;
    assert_eq!(count(&tries), 1);

    open.send_replace(true);
    reached(&service, &first, "completed").await;
    reached(&service, &third, "completed").await;
    assert_eq!(count(&tries), 2);
}

#[tokio::test]
async fn a_signal_sent_before_the_wait_opens_is_delivered() {
    let rig = Rig::new();
    let tries = counter();
    let open = gate(false);
    let flow = waiting("w", Some(gated(&tries, &open)), "wait", None);
    let (_engine, service) = rig.build(vec![flow]).await;
    let id = started(&service, "w", "k").await;
    spin().await;
    let signalled = service.signal(at_run(&id, "go"), json!("early"), signal_id("s1"));
    assert_eq!(signalled.await.unwrap(), SignalOutcome::Buffered);
    open.send_replace(true);
    let run = reached(&service, &id, "completed").await;
    assert_eq!(run["result"], json!("early"));
}

#[tokio::test]
async fn cancel_stops_the_agent_and_the_child_and_cleans_up_after_the_step() {
    let rig = Rig::new();
    let tries = counter();
    let open = gate(false);
    let ends: Arc<Mutex<Vec<EndOutcome>>> = Arc::default();
    let (child_tries, child_open) = (Arc::clone(&tries), Arc::clone(&open));
    let mut child = definition("child", move |run: RunContext| {
        let (tries, open) = (Arc::clone(&child_tries), Arc::clone(&child_open));
        let (store, run_id) = (run.store.clone(), run.run_id.clone());
        let code: StepCode<Value> = Arc::new(move |_: InStep| {
            let (store, run_id) = (store.clone(), run_id.clone());
            tries.fetch_add(1, Ordering::SeqCst);
            let mut open = open.subscribe();
            async move {
                store
                    .step_thread(&run_id, "work", "thread-1", None, "turn-1")
                    .await?;
                let _ = open.wait_for(|open| *open).await;
                Ok::<Value, Cause>(json!("done"))
            }
            .boxed()
        });
        async move { step(&run, "work", returning(), code).await }
    });
    let ended = Arc::clone(&ends);
    child.on_end = Some(Arc::new(move |_: Value, end: RunEnd, _: InStep| {
        ended.lock().unwrap().push(end.outcome);
        std::future::ready(Ok::<(), Cause>(())).boxed()
    }));
    let child: Def = Arc::new(child);
    let parent = invoking("parent", Arc::clone(&child), None);
    let (_engine, service) = rig.build(vec![parent, child]).await;
    let id = started(&service, "parent", "k").await;
    spin().await;
    assert_eq!(count(&tries), 1);

    let cancelling = {
        let (service, id) = (Arc::clone(&service), id.clone());
        tokio::spawn(async move { service.cancel(&id, Some("no")).await })
    };
    spin().await;
    assert_eq!(*rig.agents.interrupted.lock().unwrap(), ["thread-1"]);
    assert!(ends.lock().unwrap().is_empty());
    let runs = service.list(None).await.unwrap();
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().all(|run| run["status"] == "cancelled"));

    open.send_replace(true);
    cancelling.await.unwrap().unwrap();
    assert_eq!(*ends.lock().unwrap(), [EndOutcome::Cancelled]);
}

#[tokio::test]
async fn a_failed_stop_is_retried_by_a_later_sweep() {
    let rig = Rig::new();
    rig.agents.interrupt_failures.store(1, Ordering::SeqCst);
    let open = gate(false);
    let (step_store, step_open) = (rig.fixture.store.clone(), Arc::clone(&open));
    let flow: Def = Arc::new(definition("w", move |run: RunContext| {
        let (store, run_id) = (step_store.clone(), run.run_id.clone());
        let open = Arc::clone(&step_open);
        let code: StepCode<Value> = Arc::new(move |_: InStep| {
            let (store, run_id, open) = (store.clone(), run_id.clone(), Arc::clone(&open));
            let mut open = open.subscribe();
            async move {
                store
                    .step_thread(&run_id, "work", "thread-1", None, "turn-1")
                    .await?;
                let _ = open.wait_for(|open| *open).await;
                Ok::<Value, Cause>(json!("done"))
            }
            .boxed()
        });
        async move { step(&run, "work", returning(), code).await }
    }));
    let (_engine, service) = rig.build(vec![flow]).await;
    let id = started(&service, "w", "k").await;
    spin().await;

    service.cancel(&id, Some("no")).await.unwrap();
    let detail = service.get(&id).await.unwrap();
    assert_eq!(detail["run"]["status"], json!("cancelled"));
    assert_eq!(detail["steps"][0]["status"], json!("running"));
    assert!(rig.agents.interrupted.lock().unwrap().is_empty());

    service.sweep().await.unwrap();
    spin().await;
    assert_eq!(*rig.agents.interrupted.lock().unwrap(), ["thread-1"]);
    let detail = service.get(&id).await.unwrap();
    assert_eq!(detail["steps"][0]["status"], json!("failed"));
    assert_eq!(detail["steps"][0]["detail"], json!("cancelled"));
}

#[tokio::test]
async fn an_invoking_run_gets_the_childs_result_and_no_other_parent_takes_its_key() {
    let rig = Rig::new();
    let child: Def = Arc::new(definition("child", |_: RunContext| async {
        Ok::<Value, Cause>(json!("from child"))
    }));
    let options = Some(json!({ "key": "shared" }));
    let parent = invoking("parent", Arc::clone(&child), options);
    let (_engine, service) = rig.build(vec![parent, child]).await;
    let first = started(&service, "parent", "p1").await;
    let run = reached(&service, &first, "completed").await;
    assert_eq!(run["result"], json!("from child"));

    let second = started(&service, "parent", "p2").await;
    let run = reached(&service, &second, "paused").await;
    let detail = run["detail"].as_str().unwrap();
    assert!(detail.contains("was started by something else"), "{detail}");
}

#[tokio::test]
async fn the_same_key_twice_is_one_run() {
    let rig = Rig::new();
    let tries = counter();
    let flow: Def = Arc::new(one_step("w", failing(&tries, 0)));
    let (_engine, service) = rig.build(vec![flow]).await;
    let first = started(&service, "w", "k").await;
    assert_eq!(started(&service, "w", "k").await, first);
    reached(&service, &first, "completed").await;
    assert_eq!(started(&service, "w", "k").await, first);
    spin().await;
    assert_eq!(count(&tries), 1);
}

#[tokio::test]
async fn a_run_of_another_engine_is_paused_and_never_executed() {
    let rig = Rig::new();
    let run_id = execution_id("w@1", "k");
    let row = workflow_store::RunStarted {
        run_id: run_id.clone(),
        workflow: "w".to_owned(),
        version: 1.0,
        engine_tag: "w@1".to_owned(),
        idempotency_key: "k".to_owned(),
        input: json!({}),
        parent: None,
    };
    rig.fixture.store.run_started(&row).await.unwrap();
    let store = &rig.fixture.store;
    store.step_started(&run_id, "work", "step").await.unwrap();

    let tries = counter();
    let flow: Def = Arc::new(one_step("w", failing(&tries, 0)));
    let (_engine, service) = rig.build(vec![flow]).await;
    let paused = reached(&service, &run_id, "paused").await;
    assert_eq!(paused["detail"], json!(NOT_OUR_RUN));
    let refused = service.resume(&run_id).await.unwrap_err();
    assert_eq!(refused.message(), NOT_OUR_RUN);
    assert_eq!(started(&service, "w", "k").await, run_id);
    spin().await;
    assert_eq!(count(&tries), 0);
}

#[tokio::test]
async fn a_sleep_survives_a_rebuild_and_wakes_when_the_time_has_passed() {
    let rig = Rig::new();
    let flow: Def = Arc::new(definition("w", |run: RunContext| async move {
        sleep(&run, "nap", &json!("2 hours")).await?;
        Ok::<Value, Cause>(json!("woke"))
    }));
    let (engine, service) = rig.build(vec![Arc::clone(&flow)]).await;
    let id = started(&service, "w", "k").await;
    reached(&service, &id, "waiting").await;
    spin().await;
    engine.close().await;

    rig.advance(Duration::from_secs(60 * 60));
    let (_engine, service) = rig.build(vec![flow]).await;
    spin().await;
    let run = rig.fixture.store.run(&id).await.unwrap().unwrap();
    assert_eq!(run.status, "waiting");
    rig.advance(Duration::from_secs(60 * 60));
    let run = reached(&service, &id, "completed").await;
    assert_eq!(run["result"], json!("woke"));
}

fn turn(timeout_ms: Option<u32>) -> Def {
    let mut agent = json!({
        "step": "go",
        "turn": { "threadId": "thread-1", "turnId": "turn-1" },
        "owesOutput": false,
        "onFailure": "pause",
    });
    if let Some(timeout) = timeout_ms {
        agent["startedAt"] = json!(0.0);
        agent["timeoutMs"] = json!(timeout);
    }
    waiting("w", None, "agent", Some(json!({ "agent": agent })))
}

fn replied(reply: &str) -> AgentResult {
    AgentResult {
        ending: "completed".to_owned(),
        detail: String::new(),
        reply: reply.to_owned(),
        output: None,
        usage_limited: None,
        reset_at: None,
    }
}

#[tokio::test]
async fn an_agents_turn_that_ends_after_a_rebuild_wakes_the_run() {
    let rig = Rig::new();
    let flow = turn(None);
    let (engine, service) = rig.build(vec![Arc::clone(&flow)]).await;
    let id = started(&service, "w", "k").await;
    reached(&service, &id, "waiting").await;
    service.sweep().await.unwrap();
    spin().await;
    engine.close().await;

    let (_engine, service) = rig.build(vec![flow]).await;
    spin().await;
    let answer = Some(Ok(replied("all done")));
    rig.agents.answer.send_replace(answer);
    let run = reached(&service, &id, "completed").await;
    assert_eq!(run["result"]["result"]["reply"], json!("all done"));
}

#[tokio::test]
async fn a_usage_limited_turn_waits_for_the_reset_and_then_completes() {
    let rig = Rig::new();
    let (_engine, service) = rig.build(vec![turn(None)]).await;
    let id = started(&service, "w", "k").await;
    reached(&service, &id, "waiting").await;
    rig.agents.answer.send_replace(Some(Ok(AgentResult {
        ending: "failed".to_owned(),
        detail: "failed".to_owned(),
        reply: String::new(),
        output: None,
        usage_limited: Some(true),
        reset_at: Some("1970-01-01T00:01:00.000Z".to_owned()),
    })));
    spin().await;
    assert_eq!(
        rig.fixture.store.run(&id).await.unwrap().unwrap().status,
        "waiting"
    );
    rig.agents
        .answer
        .send_replace(Some(Ok(replied("all done"))));
    rig.advance(Duration::from_secs(60));
    let run = reached(&service, &id, "completed").await;
    assert_eq!(run["result"]["result"]["reply"], json!("all done"));
}

#[tokio::test]
async fn an_agents_thread_that_is_gone_wakes_the_run_as_lost() {
    let rig = Rig::new();
    let (_engine, service) = rig.build(vec![turn(None)]).await;
    let id = started(&service, "w", "k").await;
    reached(&service, &id, "waiting").await;
    let gone = WorkflowAgentError {
        reason: "gone".to_owned(),
    };
    rig.agents.answer.send_replace(Some(Err(gone)));
    service.sweep().await.unwrap();
    let run = reached(&service, &id, "completed").await;
    assert_eq!(run["result"], json!({ "lost": "gone" }));
}

#[tokio::test]
async fn an_agents_turn_past_its_timeout_is_interrupted() {
    let rig = Rig::new();
    let (_engine, service) = rig.build(vec![turn(Some(60_000))]).await;
    let id = started(&service, "w", "k").await;
    reached(&service, &id, "waiting").await;
    service.sweep().await.unwrap();
    spin().await;
    assert!(rig.agents.interrupted.lock().unwrap().is_empty());
    rig.advance(Duration::from_secs(60));
    let run = reached(&service, &id, "completed").await;
    assert_eq!(run["result"]["result"]["ending"], json!("stopped"));
    assert_eq!(*rig.agents.interrupted.lock().unwrap(), ["thread-1"]);
}

#[tokio::test]
async fn a_hook_takes_its_token_only_runs_a_retry_once_and_has_a_limit() {
    let rig = Rig::new();
    let mut flow = definition("w", |_: RunContext| async {
        Ok::<Value, Cause>(Value::Null)
    });
    flow.triggers = vec![Trigger::Webhook {
        trigger: WebhookTrigger {
            kind: "webhook".to_owned(),
            name: "in".to_owned(),
            key: None,
        },
        fires: None,
    }];
    let (_engine, service) = rig.build(vec![Arc::new(flow)]).await;
    let hooks = service.hooks().await.unwrap();
    let path = hooks[0]["path"].as_str().unwrap();
    let token = path.rsplit('/').next().unwrap().to_owned();
    let delivery = |token: &str, sent: u32| Delivery {
        hook_id: hook_id("w", "in"),
        token: token.to_owned(),
        request: json!({
            "method": "POST",
            "headers": { "x-github-delivery": sent.to_string() },
            "query": "",
            "body": "",
        }),
        delivery_id: None,
    };

    let wrong = service.deliver(delivery("wrong", 0)).await.unwrap();
    assert!(wrong.is_none());
    let first = service.deliver(delivery(&token, 0)).await.unwrap();
    let again = service.deliver(delivery(&token, 0)).await.unwrap();
    assert!(first.is_some());
    assert_eq!(first, again);
    for sent in 1..60 {
        service.deliver(delivery(&token, sent)).await.unwrap();
    }
    let busy = service.deliver(delivery(&token, 60)).await.unwrap_err();
    assert!(matches!(busy, WorkflowError::HookBusy(_)), "{busy}");
    assert_eq!(service.list(None).await.unwrap().len(), 60);
}

#[tokio::test]
async fn a_schedule_starts_one_run_when_it_is_due() {
    let rig = Rig::new();
    let mut flow = definition("w", |_: RunContext| async {
        Ok::<Value, Cause>(Value::Null)
    });
    flow.triggers = vec![Trigger::Schedule {
        trigger: ScheduleTrigger {
            kind: "schedule".to_owned(),
            id: "every:60000".to_owned(),
            schedule: ScheduledTaskSchedule::Interval { every_ms: 60_000 },
        },
        fires: None,
    }];
    let (_engine, service) = rig.build(vec![Arc::new(flow)]).await;
    service.sweep().await.unwrap();
    spin().await;
    assert!(service.list(None).await.unwrap().is_empty());
    rig.advance(Duration::from_secs(60));
    service.sweep().await.unwrap();
    service.sweep().await.unwrap();
    spin().await;
    assert_eq!(service.list(None).await.unwrap().len(), 1);
}

#[tokio::test]
async fn an_unrepresentable_schedule_does_not_stop_a_paused_run_resuming() {
    let rig = Rig::new();
    let tries = counter();
    let mut paused = one_step("paused", failing(&tries, 1));
    paused.resume_after = vec![Duration::from_secs(300)];
    let mut oversized = definition("oversized", |_: RunContext| async {
        Ok::<Value, Cause>(Value::Null)
    });
    oversized.triggers = vec![Trigger::Schedule {
        trigger: ScheduleTrigger {
            kind: "schedule".to_owned(),
            id: format!("every:{}", i64::MAX),
            schedule: ScheduledTaskSchedule::Interval { every_ms: i64::MAX },
        },
        fires: None,
    }];
    let (_engine, service) = rig.build(vec![Arc::new(oversized), Arc::new(paused)]).await;
    let id = started(&service, "paused", "k").await;
    reached(&service, &id, "paused").await;
    spin().await;

    rig.advance(Duration::from_secs(300));
    service.sweep().await.unwrap();
    reached(&service, &id, "completed").await;
    assert_eq!(count(&tries), 2);
}

#[tokio::test]
async fn watch_and_counts_give_a_snapshot_first_and_then_the_change() {
    let rig = Rig::new();
    let (_engine, service) = rig.build(vec![waiting("w", None, "ask", None)]).await;
    let mut watching = service.watch();
    let mut counting = service.counts();
    let first = watching.next().await.unwrap();
    assert_eq!(first["runs"], json!([]));
    assert_eq!(counting.next().await.unwrap()["total"], json!(0));

    let id = started(&service, "w", "k").await;
    reached(&service, &id, "waiting").await;
    spin().await;
    let changed = watching.next().await.unwrap();
    assert_eq!(changed["runs"][0]["runId"], json!(id));
    assert_eq!(counting.next().await.unwrap()["total"], json!(1));
}

#[tokio::test]
async fn a_step_whose_result_is_damaged_waits_for_a_person() {
    let rig = Rig::new();
    let before = counter();
    let flows = vec![waiting("w", Some(failing(&before, 0)), "ask", None)];
    let (engine, service) = rig.build(flows.clone()).await;
    let id = started(&service, "w", "k").await;
    reached(&service, &id, "waiting").await;
    spin().await;
    engine.close().await;
    let damage = "UPDATE workflow_engine_journal SET value_json = '{' WHERE kind = 'activity'";
    let damaged = rig
        .fixture
        .sql
        .run(|connection| connection.execute(damage, []));
    assert!(damaged.await.unwrap() > 0);

    let (_engine, service) = rig.build(flows).await;
    service.sweep().await.unwrap();
    let run = reached(&service, &id, "paused").await;
    let detail = run["detail"].as_str().unwrap();
    assert!(detail.contains("cannot be read"), "{detail}");
    assert_eq!(count(&before), 1);
    service.resume(&id).await.unwrap();
    reached(&service, &id, "waiting").await;
    assert_eq!(count(&before), 2);
}

#[tokio::test]
async fn a_damaged_result_is_a_defect_and_not_a_refusal() {
    let rig = Rig::new();
    let flows = vec![waiting("w", Some(failing(&counter(), 0)), "ask", None)];
    let (_engine, service) = rig.build(flows).await;
    let id = started(&service, "w", "k").await;
    reached(&service, &id, "waiting").await;
    let damage = "UPDATE workflow_steps SET result_json = '{' WHERE name = 'before'";
    let damaged = rig
        .fixture
        .sql
        .run(|connection| connection.execute(damage, []));
    assert_eq!(damaged.await.unwrap(), 1);
    let broke = service.get(&id).await.unwrap_err();
    assert!(matches!(broke, WorkflowError::Broke(_)), "{broke}");
}
