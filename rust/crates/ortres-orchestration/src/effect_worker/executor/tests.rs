use std::path::PathBuf;
use std::sync::Mutex;

use futures::stream::BoxStream;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2SessionRuntime, ProviderAdapterV2SubagentOutcome,
    ProviderAdapterV2SubagentOutcomeStatus,
};
use pretty_assertions::assert_eq;
use tokio::sync::Notify;

use super::*;
use crate::checkpoint_rollback_service::RollbackFailureReason;
use crate::checkpoint_rollback_service::service::GIT_INDEX_LOCKED_DETAIL;
use crate::effect_outbox::OrchestrationEffectStatusV2;
use crate::effect_worker::StartedAttempt;
use crate::effect_worker::test_support::{FakeSettings, FakeThreads, Recovered, records};
use crate::orchestrator::world::services::WorldAdapters;
use crate::provider_session_manager::{
    ForgetLoadedProviderThreadInput, OpenProviderSessionInput, ProviderSessionManagerV2Error,
    ProviderSessionManagerV2Result, ReleaseProviderSessionInput, ReleaseUnlessBusyInput,
};
use crate::provider_turn_control_service::{
    ProviderTurnControlError, ProviderTurnControlOperation,
};
use crate::resource_cleanup_service::{
    DeviceCloseInput, DeviceSession, ResourceOwners, TerminalCloseInput, layer,
};
use crate::run_finalization_service::RunFinalizationError;
use crate::runtime_request_service::RuntimeRequestFailureReason;

const THREAD: &str = "thread:effect-worker-restart";
const OLD_SESSION: &str = "provider-session:effect-worker-restart:old";
const PROVIDER_THREAD: &str = "provider-thread:effect-worker-restart";
const PROVIDER_TURN: &str = "provider-turn:effect-worker-restart";
const ATTEMPT: &str = "run-attempt:effect-worker-restart";
const RUN: &str = "run:effect-worker-restart";
const MESSAGE: &str = "message:effect-worker-steer";
/// 2026-10-03T12:00:00.000Z
const NOW: i64 = 1_791_028_800_000;
const NOW_ISO: &str = "2026-10-03T12:00:00.000Z";

#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<String>>>);

impl Events {
    fn push(&self, event: impl Into<String>) {
        self.0.lock().unwrap().push(event.into());
    }

    fn list(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

type Interrupt = dyn Fn(
        &ProviderTurnInterruptInput,
    ) -> Result<Option<ProviderAdapterV2SubagentOutcome>, ProviderTurnControlError>
    + Send
    + Sync;
type Controlling = dyn Fn() -> Result<(), ProviderTurnControlError> + Send + Sync;
type Detach = dyn Fn() -> ProviderSessionManagerV2Result<()> + Send + Sync;
type Start = dyn Fn() -> Result<(), StartRunExit> + Send + Sync;
type FailStarting = dyn Fn() -> Result<(), FailStartingRunError> + Send + Sync;
type Answering = BoxFuture<'static, Result<(), RuntimeRequestResponseExecutionError>>;
type Respond = dyn Fn() -> Answering + Send + Sync;
type Rollback = dyn Fn() -> Result<(), RollbackFailure> + Send + Sync;

struct RecordedThreads {
    inner: Arc<FakeThreads>,
    events: Events,
    inputs: Events,
}

impl EffectThreads for RecordedThreads {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ThreadCallError>> {
        self.inner.get_thread_records(thread_id, fields, filter)
    }

    fn dispatch(&self, command: Value) -> BoxFuture<'_, Result<(), ThreadCallError>> {
        self.events.push(command["type"].as_str().unwrap());
        self.inner.dispatch(command)
    }

    fn recover_delegated_task<'a>(
        &'a self,
        thread_id: &'a str,
        source_run_id: Option<&'a str>,
        completed_run_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), ThreadCallError>> {
        self.events.push("recover-child");
        self.inner
            .recover_delegated_task(thread_id, source_run_id, completed_run_id)
    }

    fn stop_delegated_tasks<'a>(
        &'a self,
        thread_id: &'a str,
        command_id: &'a str,
        reason: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), ThreadCallError>> {
        (self.inputs).push(format!("stop {thread_id} {command_id} {reason:?}"));
        self.inner
            .stop_delegated_tasks(thread_id, command_id, reason)
    }
}

struct Control {
    events: Events,
    inputs: Events,
    interrupt: Box<Interrupt>,
    steer: Box<Controlling>,
    await_terminal: Box<Controlling>,
}

impl ProviderTurnControlServiceV2Shape for Control {
    fn interrupt(
        &self,
        input: ProviderTurnInterruptInput,
    ) -> BoxFuture<'_, Result<Option<ProviderAdapterV2SubagentOutcome>, ProviderTurnControlError>>
    {
        let interrupted = (self.interrupt)(&input);
        Box::pin(async move { interrupted })
    }

    fn steer(
        &self,
        input: ProviderTurnSteerInput,
    ) -> BoxFuture<'_, Result<(), ProviderTurnControlError>> {
        self.inputs.push(format!("{input:?}"));
        let steered = (self.steer)();
        Box::pin(async move { steered })
    }

    fn apply_model_selection(
        &self,
        input: ApplyModelSelectionInput,
    ) -> BoxFuture<'_, Result<(), ProviderTurnApplyError>> {
        self.inputs.push(format!("{input:?}"));
        Box::pin(async { Ok(()) })
    }

    fn apply_thread_title(
        &self,
        input: ApplyThreadTitleInput,
    ) -> BoxFuture<'_, Result<(), ProviderTurnApplyError>> {
        self.inputs.push(format!("{input:?}"));
        Box::pin(async { Ok(()) })
    }

    fn interrupt_and_await_terminal(
        &self,
        input: InterruptAndAwaitTerminalInput,
    ) -> BoxFuture<'_, Result<(), ProviderTurnControlError>> {
        self.inputs.push(format!("{input:?}"));
        self.events
            .push(match input.replacement_provider_session_id {
                Some(replacement) => format!("interrupt:{replacement}"),
                None => "interrupt".to_owned(),
            });
        let ended = (self.await_terminal)();
        Box::pin(async move { ended })
    }
}

struct Sessions {
    events: Events,
    inputs: Events,
    detach: Box<Detach>,
}

impl ProviderSessionManagerV2Shape for Sessions {
    fn shutdown(&self) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn open(
        &self,
        _: OpenProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<Arc<dyn ProviderAdapterV2SessionRuntime>>>
    {
        panic!("unused open")
    }

    fn get(
        &self,
        _: &str,
    ) -> BoxFuture<
        'static,
        ProviderSessionManagerV2Result<Option<Arc<dyn ProviderAdapterV2SessionRuntime>>>,
    > {
        Box::pin(async { Ok(None) })
    }

    fn is_live(&self, _: &str) -> bool {
        false
    }

    fn close(&self, _: &str) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn close_instance(&self, _: &str) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn release(
        &self,
        _: ReleaseProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        self.events.push("release");
        Box::pin(async { Ok(()) })
    }

    fn detach(
        &self,
        input: DetachProviderSessionInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        self.inputs.push(format!("{input:?}"));
        self.events
            .push(format!("detach:{}", input.detail.unwrap_or_default()));
        let detached = (self.detach)();
        Box::pin(async move { detached })
    }

    fn release_unless_busy(
        &self,
        _: ReleaseUnlessBusyInput,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn other_working_threads(&self, _: &str, _: &str) -> BoxFuture<'static, Vec<String>> {
        Box::pin(async { Vec::new() })
    }

    fn forget_loaded_provider_thread(&self, _: ForgetLoadedProviderThreadInput) {}

    fn subscribe_prompt_suggestion(&self, _: &str) -> BoxStream<'static, Option<Value>> {
        Box::pin(futures::stream::empty())
    }
}

struct Starts {
    events: Events,
    inputs: Events,
    start: Box<Start>,
    fail: Box<FailStarting>,
}

impl EffectTurnStarts for Starts {
    fn start(&self, input: StartRunInput) -> BoxFuture<'_, Result<(), StartRunExit>> {
        self.inputs.push(format!("{input:?}"));
        self.events.push("start");
        let started = (self.start)();
        Box::pin(async move { started })
    }

    fn fail_starting_run(
        &self,
        input: FailStartingRunInput,
    ) -> BoxFuture<'_, Result<(), FailStartingRunError>> {
        assert_eq!(input.thread_id, THREAD);
        assert_eq!(input.run_id, RUN);
        self.events.push(format!(
            "fail-starting:{}:{}",
            input.attempt.attempt_id, input.attempt.root_node_id
        ));
        let failed = (self.fail)();
        Box::pin(async move { failed })
    }
}

struct Requests {
    inputs: Events,
    respond: Box<Respond>,
}

impl RuntimeRequestServiceV2Shape for Requests {
    fn respond(
        &self,
        input: RuntimeRequestRespondInput,
    ) -> BoxFuture<'_, Result<(), RuntimeRequestResponseExecutionError>> {
        self.inputs.push(format!("{input:?}"));
        (self.respond)()
    }
}

struct Rollbacks {
    inputs: Events,
    rollback: Box<Rollback>,
}

impl EffectRollbacks for Rollbacks {
    fn execute(&self, input: RollbackInput) -> BoxFuture<'_, Result<(), RollbackFailure>> {
        self.inputs.push(format!("{input:?}"));
        let rolled_back = (self.rollback)();
        Box::pin(async move { rolled_back })
    }
}

struct Attachments {
    events: Events,
    referenced: Vec<String>,
}

impl EffectAttachments for Attachments {
    fn get_thread_attachment_ids<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<String>, RunExecutionCause>> {
        self.events.push(format!("referenced:{thread_id}"));
        Box::pin(async { Ok(self.referenced.clone()) })
    }
}

impl EffectNativeThreads for Events {
    fn delete_native_thread<'a>(
        &'a self,
        provider_instance_id: &'a str,
        native_thread_id: &'a str,
    ) -> BoxFuture<'a, Result<(), RunExecutionCause>> {
        self.push(format!("delete {provider_instance_id} {native_thread_id}"));
        Box::pin(async { Ok(()) })
    }
}

impl EffectRunFinalization for Events {
    fn finalize(
        &self,
        input: CaptureExecuteInput,
    ) -> BoxFuture<'_, Result<(), RunFinalizationError>> {
        let CaptureExecuteInput {
            thread_id,
            run_id,
            scope_id,
        } = input;
        self.push(format!("finalize {thread_id} {run_id} {scope_id}"));
        Box::pin(async { Ok(()) })
    }
}

impl EffectThreadTitles for Events {
    fn execute<'a>(
        &'a self,
        thread_id: &'a str,
        request_id: &'a str,
        kind: &'a Value,
    ) -> BoxFuture<'a, Result<(), RunExecutionCause>> {
        self.push(format!("title {thread_id} {request_id} {kind}"));
        Box::pin(async { Ok(()) })
    }
}

/// `layerExecutorFor`: a case changes the fields it needs, then builds the executor.
struct Fixture {
    events: Events,
    /// Every input that a service was called with.
    inputs: Events,
    threads: Arc<FakeThreads>,
    settings: FakeSettings,
    interrupt: Box<Interrupt>,
    steer: Box<Controlling>,
    await_terminal: Box<Controlling>,
    detach: Box<Detach>,
    start: Box<Start>,
    fail_starting: Box<FailStarting>,
    respond: Box<Respond>,
    rollback: Box<Rollback>,
    referenced: Vec<String>,
    resource_cleanup: ResourceCleanupService,
}

impl Fixture {
    fn new() -> Self {
        Self {
            events: Events::default(),
            inputs: Events::default(),
            threads: Arc::new(FakeThreads::of(records(&json!({})))),
            settings: FakeSettings::of(json!({})),
            interrupt: Box::new(|_: &ProviderTurnInterruptInput| Ok(None)),
            steer: Box::new(|| Ok(())),
            await_terminal: Box::new(|| Ok(())),
            detach: Box::new(|| Ok(())),
            start: Box::new(|| Ok(())),
            fail_starting: Box::new(|| Ok(())),
            respond: Box::new(|| -> Answering { Box::pin(async { Ok(()) }) }),
            rollback: Box::new(|| Ok(())),
            referenced: Vec::new(),
            resource_cleanup: ResourceCleanupService::default(),
        }
    }

    fn executor(self) -> OrchestrationEffectExecutorV2 {
        let (events, inputs) = (self.events, self.inputs);
        layer_executor(EffectExecutorServices {
            threads: Arc::new(RecordedThreads {
                inner: self.threads,
                events: events.clone(),
                inputs: inputs.clone(),
            }),
            settings: Arc::new(self.settings),
            provider_adapters: Arc::new(WorldAdapters),
            native_threads: Arc::new(inputs.clone()),
            provider_sessions: Arc::new(Sessions {
                events: events.clone(),
                inputs: inputs.clone(),
                detach: self.detach,
            }),
            provider_turn_control: Arc::new(Control {
                events: events.clone(),
                inputs: inputs.clone(),
                interrupt: self.interrupt,
                steer: self.steer,
                await_terminal: self.await_terminal,
            }),
            provider_turn_start: Arc::new(Starts {
                events: events.clone(),
                inputs: inputs.clone(),
                start: self.start,
                fail: self.fail_starting,
            }),
            runtime_requests: Arc::new(Requests {
                inputs: inputs.clone(),
                respond: self.respond,
            }),
            checkpoint_rollback: Arc::new(Rollbacks {
                inputs: inputs.clone(),
                rollback: self.rollback,
            }),
            run_finalization: Arc::new(inputs.clone()),
            resource_cleanup: self.resource_cleanup,
            attachments: Arc::new(Attachments {
                events,
                referenced: self.referenced,
            }),
            thread_titles: Arc::new(inputs),
            now: Arc::new(|| NOW),
        })
    }
}

fn effect(request: Request) -> OrchestrationEffectV2 {
    OrchestrationEffectV2 {
        id: "effect:executor".to_owned(),
        command_id: "command:executor".to_owned(),
        thread_id: THREAD.to_owned(),
        request,
        status: OrchestrationEffectStatusV2::Running,
        attempt_count: 1,
        available_at: NOW_ISO.to_owned(),
        lease_owner: Some("test-worker".to_owned()),
        created_at: NOW_ISO.to_owned(),
        updated_at: NOW_ISO.to_owned(),
        completed_at: None,
        last_error: None,
    }
}

fn retried(result: Executed) -> String {
    match result {
        Err(EffectExecutionError::Retry(message)) => message,
        other => panic!("expected a retry, got {other:?}"),
    }
}

fn interrupt_request(subagent: Option<Value>) -> Request {
    Request::ProviderTurnInterrupt {
        provider_session_id: OLD_SESSION.to_owned(),
        provider_thread_id: PROVIDER_THREAD.to_owned(),
        provider_turn_id: PROVIDER_TURN.to_owned(),
        subagent,
    }
}

fn control_error(operation: ProviderTurnControlOperation, cause: &str) -> ProviderTurnControlError {
    ProviderTurnControlError {
        thread_id: THREAD.to_owned(),
        operation,
        provider_turn_id: PROVIDER_TURN.to_owned(),
        turn_completed: None,
        steer_declined: None,
        unresponsive: None,
        cause: Some(RunExecutionCause(json!(cause))),
    }
}

// apps/server/src/orchestration-v2/EffectWorker.test.ts:189
#[tokio::test]
async fn settles_a_stopped_run_or_flags_the_stop_by_what_the_adapter_reports() {
    for (name, unresponsive, dispatched) in [
        (
            "settles a stopped run when its adapter has already lost the native turn",
            false,
            "thread.background-work.settle",
        ),
        (
            "leaves the run running and flags the Stop when the provider never confirms it",
            true,
            "thread.interrupt.unresponsive",
        ),
    ] {
        let mut fixture = Fixture::new();
        fixture.interrupt = Box::new(move |_: &ProviderTurnInterruptInput| {
            let cause = if unresponsive {
                "Timed out."
            } else {
                "Provider turn is not active."
            };
            let mut error = control_error(ProviderTurnControlOperation::Interrupt, cause);
            error.unresponsive = unresponsive.then_some(true);
            Err(error)
        });
        let events = fixture.events.clone();
        let executor = fixture.executor();
        executor
            .execute(effect(interrupt_request(None)), false)
            .await
            .expect(name);
        assert_eq!(events.list(), [dispatched], "{name}");
    }
}

fn restore_failure(detail: &str) -> RollbackFailure {
    RollbackFailure {
        reason: RollbackFailureReason::UnexpectedFailure,
        thread_id: THREAD.to_owned(),
        provider_thread_id: PROVIDER_THREAD.to_owned(),
        checkpoint_id: "checkpoint:effect-worker-rollback".to_owned(),
        cause: Some(RollbackCause::Restore(RunExecutionCause(json!({
            "_tag": "CheckpointRestoreError",
            "scopeId": "checkpoint-scope:effect-worker-rollback",
            "checkpointId": "checkpoint:effect-worker-rollback",
            "cause": {
                "_tag": "VcsProcessExitError",
                "operation": "GitVcsDriverCore.restoreCheckpoint",
                "command": "git",
                "cwd": "/private/repo",
                "exitCode": 128,
                "detail": detail,
                "failureKind": "command-failed",
            },
        })))),
    }
}

// apps/server/src/orchestration-v2/EffectWorker.test.ts:261
#[tokio::test]
async fn reports_a_rollback_blocked_only_after_the_last_attempt() {
    for (name, detail, message) in [
        (
            "a held Git index lock",
            GIT_INDEX_LOCKED_DETAIL,
            GIT_INDEX_LOCKED_DETAIL,
        ),
        (
            "raw Git output",
            "error: could not clean /private/repo/secret.txt",
            ROLLBACK_FAILED_MESSAGE,
        ),
    ] {
        let mut fixture = Fixture::new();
        fixture.rollback = Box::new(move || Err(restore_failure(detail)));
        let threads = fixture.threads.clone();
        let inputs = fixture.inputs.clone();
        let executor = fixture.executor();
        let rollback = effect(Request::ProviderThreadRollback {
            restore_files: Some(true),
            provider_thread_id: PROVIDER_THREAD.to_owned(),
            checkpoint_id: "checkpoint:effect-worker-rollback".to_owned(),
            scope_id: "checkpoint-scope:effect-worker-rollback".to_owned(),
        });
        assert!(
            executor.execute(rollback.clone(), true).await.is_err(),
            "{name}"
        );
        assert!(threads.commands().is_empty(), "{name}");
        assert!(executor.execute(rollback, false).await.is_err(), "{name}");
        let input = RollbackInput {
            thread_id: THREAD.to_owned(),
            provider_thread_id: PROVIDER_THREAD.to_owned(),
            checkpoint_id: "checkpoint:effect-worker-rollback".to_owned(),
            scope_id: "checkpoint-scope:effect-worker-rollback".to_owned(),
            restore_files: Some(true),
            request_id: Some("command:executor".to_owned()),
        };
        let input = format!("{input:?}");
        assert_eq!(inputs.list(), [input.clone(), input], "{name}");
        assert_eq!(
            threads.commands(),
            [json!({
                "type": "checkpoint.rollback.fail",
                "commandId": "command:executor:rollback-failed",
                "threadId": THREAD,
                "requestId": "command:executor",
                "message": message,
            })],
            "{name}"
        );
    }
}

fn respond_request() -> Request {
    Request::RuntimeRequestRespond {
        provider_session_id: OLD_SESSION.to_owned(),
        request_id: "runtime-request:effect-worker-interrupted".to_owned(),
        decision: None,
        feedback: None,
        answers: Some(json!({ "next": "Ship it" })),
    }
}

#[tokio::test]
async fn answers_a_request_with_all_that_the_effect_carries() {
    let fixture = Fixture::new();
    let inputs = fixture.inputs.clone();
    let executor = fixture.executor();
    let request = Request::RuntimeRequestRespond {
        provider_session_id: OLD_SESSION.to_owned(),
        request_id: "runtime-request:effect-worker-interrupted".to_owned(),
        decision: Some(json!("acceptForSession")),
        feedback: Some("Not on main".to_owned()),
        answers: Some(json!({ "next": "Ship it" })),
    };
    executor.execute(effect(request), false).await.unwrap();
    let input = RuntimeRequestRespondInput {
        thread_id: THREAD.to_owned(),
        provider_session_id: OLD_SESSION.to_owned(),
        request_id: "runtime-request:effect-worker-interrupted".to_owned(),
        decision: Some(serde_json::from_value(json!("acceptForSession")).unwrap()),
        feedback: Some("Not on main".to_owned()),
        answers: Some(json!({ "next": "Ship it" })),
    };
    assert_eq!(inputs.list(), [format!("{input:?}")]);
}

fn respond_error() -> RuntimeRequestResponseExecutionError {
    RuntimeRequestResponseExecutionError {
        reason: RuntimeRequestFailureReason::RequestMissing,
        thread_id: THREAD.to_owned(),
        provider_session_id: OLD_SESSION.to_owned(),
        request_id: "runtime-request:effect-worker-interrupted".to_owned(),
        cause: None,
    }
}

fn delivery_failed() -> Value {
    json!({
        "type": "runtime-request.delivery.fail",
        "commandId": "command:executor:delivery-failed",
        "threadId": THREAD,
        "requestId": "runtime-request:effect-worker-interrupted",
    })
}

// apps/server/src/orchestration-v2/EffectWorker.test.ts:306
#[tokio::test]
async fn does_not_report_an_answer_whose_last_delivery_attempt_is_interrupted() {
    let reached = Arc::new(Notify::new());
    let mut fixture = Fixture::new();
    fixture.respond = Box::new({
        let reached = reached.clone();
        move || -> Answering {
            reached.notify_one();
            Box::pin(std::future::pending())
        }
    });
    let threads = fixture.threads.clone();
    let executor = fixture.executor();
    let mut execution = executor.execute(effect(respond_request()), false);
    tokio::select! {
        biased;
        result = &mut execution => panic!("the answer never settles, got {result:?}"),
        () = reached.notified() => {}
    }
    drop(execution);
    assert!(threads.commands().is_empty());
}

#[tokio::test]
async fn records_a_failed_answer_delivery_only_after_the_last_attempt() {
    for (will_retry, commands) in [(true, Vec::new()), (false, vec![delivery_failed()])] {
        let mut fixture = Fixture::new();
        fixture.respond = Box::new(|| -> Answering { Box::pin(async { Err(respond_error()) }) });
        let threads = fixture.threads.clone();
        let executor = fixture.executor();
        let result = executor
            .execute(effect(respond_request()), will_retry)
            .await;
        assert_eq!(retried(result), respond_error().to_string());
        assert_eq!(threads.commands(), commands, "will_retry {will_retry}");
    }
}

#[tokio::test]
async fn records_an_answer_delivery_that_panicked_on_the_last_attempt() {
    let mut fixture = Fixture::new();
    fixture.respond = Box::new(|| -> Answering { panic!("respond broke") });
    let threads = fixture.threads.clone();
    let executor = fixture.executor();
    let result = executor.execute(effect(respond_request()), false).await;
    assert_eq!(
        retried(result),
        "The effect executor panicked: respond broke"
    );
    assert_eq!(threads.commands(), [delivery_failed()]);
}

#[tokio::test]
async fn keeps_the_delivery_error_when_it_cannot_be_recorded() {
    let mut fixture = Fixture::new();
    fixture.respond = Box::new(|| -> Answering { Box::pin(async { Err(respond_error()) }) });
    fixture.threads = Arc::new(FakeThreads::of(records(&json!({}))).answering(|_| {
        Err(ThreadCallError::Failed(RunExecutionCause(json!(
            "the store is gone"
        ))))
    }));
    let threads = fixture.threads.clone();
    let executor = fixture.executor();
    let result = executor.execute(effect(respond_request()), false).await;
    assert_eq!(retried(result), respond_error().to_string());
    assert_eq!(threads.commands(), [delivery_failed()]);
}

fn continuation(process_loss_count: Option<i64>) -> Request {
    Request::ProviderRuntimeContinue {
        source_run_id: RUN.to_owned(),
        process_loss_count,
        cause: None,
    }
}

// apps/server/src/orchestration-v2/EffectWorker.test.ts:677
#[tokio::test]
async fn settles_a_delegated_child_once_its_restart_continuation_fails_for_good() {
    let mut fixture = Fixture::new();
    fixture.settings = FakeSettings::continuing(true);
    fixture.threads = Arc::new(FakeThreads::reading(|_, _, _| {
        Err(ThreadCallError::Failed(RunExecutionCause(json!(
            "provider instance removed"
        ))))
    }));
    let threads = fixture.threads.clone();
    let executor = fixture.executor();
    assert!(
        executor
            .execute(effect(continuation(None)), true)
            .await
            .is_err()
    );
    assert!(threads.recovered().is_empty());
    assert!(
        executor
            .execute(effect(continuation(None)), false)
            .await
            .is_err()
    );
    assert_eq!(
        threads.recovered(),
        [Recovered {
            thread_id: THREAD.to_owned(),
            source_run_id: Some(RUN.to_owned()),
            completed_run_id: None,
        }]
    );
}

// apps/server/src/orchestration-v2/EffectWorker.test.ts:719
#[tokio::test]
async fn a_native_subagent_stop_only_repairs_provider_evidence() {
    for outcome in ["confirmed", "unconfirmed", "failed"] {
        let mut fixture = Fixture::new();
        let events = fixture.events.clone();
        fixture.interrupt = Box::new({
            let events = events.clone();
            move |input: &ProviderTurnInterruptInput| {
                let subagent = input.subagent.as_ref().expect(outcome);
                assert_eq!(subagent.native_task_id, "native-task", "{outcome}");
                events.push("stop-child");
                match outcome {
                    "failed" => Err(control_error(
                        ProviderTurnControlOperation::Interrupt,
                        "SDK stop failed",
                    )),
                    "confirmed" => Ok(Some(ProviderAdapterV2SubagentOutcome {
                        status: ProviderAdapterV2SubagentOutcomeStatus::Cancelled,
                        completed_at: NOW_ISO.into(),
                        result: Some("Stopped by Claude".to_owned()),
                    })),
                    _ => Ok(None),
                }
            }
        });
        let threads = fixture.threads.clone();
        let executor = fixture.executor();
        let subagent = json!({ "id": "subagent", "nativeTaskId": "native-task" });
        let result = executor
            .execute(effect(interrupt_request(Some(subagent))), false)
            .await;
        assert_eq!(result.is_err(), outcome == "failed", "{outcome}");
        let expected: &[&str] = if outcome == "confirmed" {
            &["stop-child", "thread.background-work.settle"]
        } else {
            &["stop-child"]
        };
        assert_eq!(events.list(), expected, "{outcome}");
        for command in threads.commands() {
            assert_eq!(command["subagent"]["id"], "subagent", "{outcome}");
            assert_eq!(
                command["subagent"]["outcome"],
                json!({
                    "status": "cancelled",
                    "completedAt": NOW_ISO,
                    "result": "Stopped by Claude",
                }),
                "{outcome}"
            );
        }
    }
}

// apps/server/src/orchestration-v2/EffectWorker.test.ts:788
#[tokio::test]
async fn enforces_process_loss_count_after_22_minutes_through_the_executor() {
    for process_loss_count in [3, 4] {
        let mut fixture = Fixture::new();
        fixture.settings = FakeSettings::continuing(true);
        fixture.threads = Arc::new(FakeThreads::of(records(&json!({
            "thread": {
                "id": THREAD,
                "projectId": "project:executor-recovery",
                "providerInstanceId": "codex",
                "archivedAt": null,
                "deletedAt": null,
                "lineage": { "parentThreadId": null, "relationshipToParent": null },
            },
            "runs": [{
                "id": RUN,
                "providerInstanceId": "codex",
                "status": "cancelled",
                "userMessageId": "message:executor-recovery",
                "requestedAt": "2026-10-03T11:38:00.000Z",
                "startedAt": "2026-10-03T11:38:00.000Z",
                "completedAt": NOW_ISO,
                "ordinal": 1,
            }],
        }))));
        let events = fixture.events.clone();
        let executor = fixture.executor();
        executor
            .execute(effect(continuation(Some(process_loss_count))), false)
            .await
            .unwrap();
        let expected: &[&str] = if process_loss_count > 3 {
            &["recover-child"]
        } else {
            &["message.dispatch", "recover-child"]
        };
        assert_eq!(events.list(), expected, "count {process_loss_count}");
    }
}

fn restart_request(session_transition: Value) -> Request {
    Request::ProviderTurnRestart {
        provider_session_id: OLD_SESSION.to_owned(),
        provider_thread_id: PROVIDER_THREAD.to_owned(),
        provider_turn_id: PROVIDER_TURN.to_owned(),
        interrupted_attempt_id: ATTEMPT.to_owned(),
        run_id: RUN.to_owned(),
        session_transition: Some(session_transition),
    }
}

fn replace_transition() -> Value {
    json!({ "type": "replace", "replacementProviderSessionId": "provider-session:new" })
}

const REPLACED: &str = "detach:Selection change requires a provider session restart.";

#[tokio::test]
async fn restarts_a_turn_only_after_its_session_is_interrupted_and_detached() {
    for (transition, interrupted, detached) in [
        (
            replace_transition(),
            "interrupt:provider-session:new",
            REPLACED,
        ),
        (
            json!({ "type": "detach" }),
            "interrupt",
            "detach:Provider thread handoff replaced this session binding.",
        ),
    ] {
        let replacement = text(&transition, "replacementProviderSessionId").map(str::to_owned);
        let fixture = Fixture::new();
        let events = fixture.events.clone();
        let inputs = fixture.inputs.clone();
        let executor = fixture.executor();
        executor
            .execute(effect(restart_request(transition)), false)
            .await
            .unwrap();
        assert_eq!(events.list(), [interrupted, detached, "start"]);
        let interrupt = InterruptAndAwaitTerminalInput {
            thread_id: THREAD.to_owned(),
            provider_session_id: OLD_SESSION.to_owned(),
            replacement_provider_session_id: replacement,
            provider_thread_id: PROVIDER_THREAD.to_owned(),
            provider_turn_id: PROVIDER_TURN.to_owned(),
            interrupted_attempt_id: ATTEMPT.to_owned(),
        };
        let detach = DetachProviderSessionInput {
            provider_session_id: OLD_SESSION.to_owned(),
            thread_id: THREAD.to_owned(),
            detail: detached.strip_prefix("detach:").map(str::to_owned),
            revoke_mcp_credential: None,
        };
        let start = StartRunInput {
            thread_id: THREAD.to_owned(),
            run_id: RUN.to_owned(),
            will_retry: false,
        };
        assert_eq!(
            inputs.list(),
            [
                format!("{interrupt:?}"),
                format!("{detach:?}"),
                format!("{start:?}")
            ]
        );
    }
}

#[tokio::test]
async fn does_not_start_a_restarted_run_after_a_failed_interrupt_or_detach() {
    for interrupt_fails in [true, false] {
        let mut fixture = Fixture::new();
        if interrupt_fails {
            fixture.await_terminal = Box::new(|| {
                Err(control_error(
                    ProviderTurnControlOperation::Restart,
                    "no answer",
                ))
            });
        } else {
            fixture.detach = Box::new(|| {
                Err(ProviderSessionManagerV2Error::Close {
                    provider_session_id: OLD_SESSION.to_owned(),
                    cause: None,
                })
            });
        }
        let events = fixture.events.clone();
        let executor = fixture.executor();
        let result = executor
            .execute(effect(restart_request(replace_transition())), false)
            .await;
        assert!(result.is_err(), "interrupt_fails {interrupt_fails}");
        let mut expected = vec!["interrupt:provider-session:new"];
        if !interrupt_fails {
            expected.push(REPLACED);
        }
        assert_eq!(events.list(), expected);
    }
}

fn start_request() -> Request {
    Request::ProviderTurnStart {
        run_id: RUN.to_owned(),
    }
}

fn start_failure(with_attempt: bool) -> StartRunExit {
    StartRunExit::Failed {
        cause: RunExecutionCause(json!("the provider did not start")),
        attempt: with_attempt.then(|| StartedAttempt {
            attempt_id: ATTEMPT.to_owned(),
            root_node_id: "node:root".to_owned(),
        }),
    }
}

#[tokio::test]
async fn fails_a_starting_run_only_after_the_last_attempt_that_names_one() {
    for (name, will_retry, with_attempt, settles) in [
        ("the last attempt", false, true, true),
        ("an earlier attempt", true, true, false),
        ("no attempt to name", false, false, false),
    ] {
        let mut fixture = Fixture::new();
        fixture.start = Box::new(move || Err(start_failure(with_attempt)));
        let events = fixture.events.clone();
        let executor = fixture.executor();
        let result = executor.execute(effect(start_request()), will_retry).await;
        if settles {
            result.expect(name);
            assert_eq!(
                events.list(),
                [
                    "start".to_owned(),
                    format!("fail-starting:{ATTEMPT}:node:root")
                ],
                "{name}"
            );
        } else {
            assert_eq!(retried(result), "the provider did not start", "{name}");
            assert_eq!(events.list(), ["start"], "{name}");
        }
    }
}

#[tokio::test]
async fn leaves_an_interrupted_last_start_unsettled() {
    let mut fixture = Fixture::new();
    fixture.start = Box::new(|| Err(StartRunExit::Interrupted));
    let events = fixture.events.clone();
    let executor = fixture.executor();
    let result = executor.execute(effect(start_request()), false).await;
    assert!(result.is_err());
    assert_eq!(events.list(), ["start"]);
}

#[tokio::test]
async fn reports_a_missing_run_state_when_the_start_cannot_be_settled() {
    let mut fixture = Fixture::new();
    fixture.start = Box::new(|| Err(start_failure(true)));
    fixture.fail_starting = Box::new(|| {
        Err(FailStartingRunError::RunStateMissing(RunExecutionCause(
            json!("the run is gone"),
        )))
    });
    let executor = fixture.executor();
    let result = executor.execute(effect(start_request()), false).await;
    assert!(
        matches!(
            &result,
            Err(EffectExecutionError::RunStateMissing(message)) if message == "the run is gone"
        ),
        "{result:?}"
    );
}

fn steer_request(model_selection: Option<Value>, ordinal: Option<u64>) -> Request {
    Request::ProviderTurnSteer {
        provider_session_id: OLD_SESSION.to_owned(),
        provider_thread_id: PROVIDER_THREAD.to_owned(),
        provider_turn_id: PROVIDER_TURN.to_owned(),
        message_id: MESSAGE.to_owned(),
        model_selection,
        steer_follow_up_after_run_ordinal: ordinal,
    }
}

/// A thread with the steered message, which also has the fields of `extra`.
fn steered_threads(extra: &Value) -> FakeThreads {
    let message = json!({
        "id": MESSAGE,
        "runId": RUN,
        "text": "Also this",
        "attachments": [],
        "createdBy": "user",
        "creationSource": "web",
    });
    FakeThreads::of(records(&json!({
        "messages": [spread(&message, extra.clone())],
        "runs": [{
            "id": RUN,
            "userMessageId": "message:first",
            "modelSelection": { "instanceId": "codex", "model": "gpt-6" },
        }],
    })))
}

fn follow_up(mode: &str) -> Value {
    json!({
        "type": "message.dispatch",
        "commandId": "command:steer-follow-up:effect:executor",
        "threadId": THREAD,
        "messageId": MESSAGE,
        "text": "Also this",
        "attachments": [],
        "dispatchMode": { "type": mode },
        "createdBy": "user",
        "creationSource": "web",
    })
}

fn steer_error(turn_completed: bool, steer_declined: bool) -> ProviderTurnControlError {
    let mut error = control_error(ProviderTurnControlOperation::Steer, "not steered");
    error.turn_completed = turn_completed.then_some(true);
    error.steer_declined = steer_declined.then_some(true);
    error
}

#[tokio::test]
async fn accepts_a_steered_delivery_only_for_a_delegated_completion() {
    let accept = json!({
        "type": "notification.delivery.accept",
        "commandId": "command:mailbox-accepted:effect:executor",
        "threadId": THREAD,
        "messageId": MESSAGE,
    });
    for (name, extra, commands) in [
        (
            "a delegated completion",
            json!({ "delegatedCompletion": { "disposition": "open" } }),
            vec![accept],
        ),
        ("a plain message", json!({}), Vec::new()),
    ] {
        let mut fixture = Fixture::new();
        fixture.threads = Arc::new(steered_threads(&extra));
        let threads = fixture.threads.clone();
        let executor = fixture.executor();
        executor
            .execute(effect(steer_request(None, None)), false)
            .await
            .expect(name);
        assert_eq!(threads.commands(), commands, "{name}");
    }
}

#[tokio::test]
async fn follows_up_a_completed_turn_by_what_the_message_is() {
    let notification = json!({ "notification": { "source": { "kind": "system" } } });
    let queued = spread(&follow_up("queue_after_active"), notification.clone());
    for (name, extra, command) in [
        ("a plain message", json!({}), follow_up("start_immediately")),
        ("a notification", notification, queued),
    ] {
        let mut fixture = Fixture::new();
        fixture.threads = Arc::new(steered_threads(&extra));
        fixture.steer = Box::new(|| Err(steer_error(true, false)));
        let threads = fixture.threads.clone();
        let executor = fixture.executor();
        executor
            .execute(effect(steer_request(None, None)), false)
            .await
            .expect(name);
        assert_eq!(threads.commands(), [command], "{name}");
    }
}

#[tokio::test]
async fn queues_a_declined_steer_with_the_requested_model() {
    let selection = json!({ "instanceId": "codex", "model": "gpt-5.4" });
    let mut fixture = Fixture::new();
    fixture.threads = Arc::new(steered_threads(&json!({})));
    fixture.steer = Box::new(|| Err(steer_error(false, true)));
    let threads = fixture.threads.clone();
    let inputs = fixture.inputs.clone();
    let executor = fixture.executor();
    executor
        .execute(
            effect(steer_request(Some(selection.clone()), Some(3))),
            false,
        )
        .await
        .unwrap();
    let command = spread(
        &follow_up("queue_after_active"),
        json!({
            "steerFollowUpOfRunId": RUN,
            "steerFollowUpAfterRunOrdinal": 3,
            "modelSelection": selection,
        }),
    );
    assert_eq!(threads.commands(), [command]);
    let steer = ProviderTurnSteerInput {
        thread_id: THREAD.to_owned(),
        provider_session_id: OLD_SESSION.to_owned(),
        provider_thread_id: PROVIDER_THREAD.to_owned(),
        provider_turn_id: PROVIDER_TURN.to_owned(),
        message_id: MESSAGE.to_owned(),
        model_selection: Some(serde_json::from_value(selection).unwrap()),
    };
    assert_eq!(inputs.list(), [format!("{steer:?}")]);
}

#[tokio::test]
async fn ends_a_follow_up_that_a_disabled_instance_refuses() {
    for disabled in [true, false] {
        let mut fixture = Fixture::new();
        fixture.threads = Arc::new(steered_threads(&json!({})).answering(move |_| {
            Err(if disabled {
                ThreadCallError::ProviderInstanceDisabled {
                    project_id: "project".to_owned(),
                    instance_id: "codex".to_owned(),
                }
            } else {
                ThreadCallError::Failed(RunExecutionCause(json!("dispatch failed")))
            })
        }));
        fixture.steer = Box::new(|| Err(steer_error(true, false)));
        let executor = fixture.executor();
        let result = executor
            .execute(effect(steer_request(None, None)), false)
            .await;
        assert_eq!(result.is_ok(), disabled, "disabled {disabled}: {result:?}");
    }
}

#[tokio::test]
async fn returns_any_other_steer_error_without_a_follow_up() {
    let mut fixture = Fixture::new();
    fixture.threads = Arc::new(steered_threads(&json!({})));
    fixture.steer = Box::new(|| Err(steer_error(false, false)));
    let threads = fixture.threads.clone();
    let executor = fixture.executor();
    let result = executor
        .execute(effect(steer_request(None, None)), false)
        .await;
    assert!(retried(result).ends_with("not steered"));
    assert!(threads.commands().is_empty());
}

struct FailingOwners(Events);

impl ResourceOwners for FailingOwners {
    fn delete_scheduled_tasks_for_thread(
        &self,
        thread_id: String,
    ) -> BoxFuture<'_, Result<(), Value>> {
        self.0.push(format!("scheduled tasks {thread_id}"));
        Box::pin(async { Ok(()) })
    }

    fn close_terminals(&self, _: TerminalCloseInput) -> BoxFuture<'_, Result<(), Value>> {
        self.0.push("terminals");
        Box::pin(async { Err(json!({ "message": "terminal broke" })) })
    }

    fn close_previews(&self, thread_id: String) -> BoxFuture<'_, Result<(), Value>> {
        self.0.push(format!("previews {thread_id}"));
        Box::pin(async { Ok(()) })
    }

    fn device_sessions_for_thread(&self, _: String) -> BoxFuture<'_, Vec<DeviceSession>> {
        Box::pin(async {
            vec![DeviceSession {
                host_id: "host".to_owned(),
                device_id: "device".to_owned(),
            }]
        })
    }

    fn close_device(&self, _: DeviceCloseInput) -> BoxFuture<'_, Result<(), Value>> {
        self.0.push("device");
        Box::pin(async { Err(json!({ "message": "device broke" })) })
    }
}

#[tokio::test]
async fn closes_devices_after_a_failed_terminal_cleanup_and_reports_the_first_failure() {
    let mut fixture = Fixture::new();
    let events = fixture.events.clone();
    fixture.resource_cleanup = layer(Arc::new(FailingOwners(events.clone())), String::new());
    let executor = fixture.executor();
    let result = executor
        .execute(effect(Request::TerminalCleanup), false)
        .await;
    let message = retried(result);
    assert!(message.ends_with("terminal broke"), "{message}");
    assert_eq!(events.list(), ["terminals", "device"]);
}

struct TempFolder(PathBuf);

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn keeps_referenced_attachments_only_when_asked_to() {
    let kept = "thread-1-00000000-0000-4000-8000-0000000000aa";
    let unused = "thread-1-00000000-0000-4000-8000-0000000000bb";
    for (index, skip_referenced) in [Some(true), Some(false), None].into_iter().enumerate() {
        let folder = TempFolder(std::env::temp_dir().join(format!(
            "ortres-effect-executor-{index}-{}",
            std::process::id()
        )));
        std::fs::create_dir_all(&folder.0).unwrap();
        let path = |id: &str| folder.0.join(format!("{id}.png"));
        for id in [kept, unused] {
            std::fs::write(path(id), "test").unwrap();
        }
        let mut fixture = Fixture::new();
        fixture.referenced = vec![kept.to_owned()];
        fixture.resource_cleanup = layer(
            Arc::new(FailingOwners(Events::default())),
            folder.0.to_str().unwrap().to_owned(),
        );
        let events = fixture.events.clone();
        let executor = fixture.executor();
        let request = Request::AttachmentCleanup {
            attachment_ids: vec![kept.to_owned(), unused.to_owned()],
            skip_referenced,
        };
        executor.execute(effect(request), false).await.unwrap();
        let skips = skip_referenced == Some(true);
        assert_eq!(path(kept).exists(), skips, "{skip_referenced:?}");
        assert!(!path(unused).exists(), "{skip_referenced:?}");
        let reads = if skips {
            vec![format!("referenced:{THREAD}")]
        } else {
            Vec::new()
        };
        assert_eq!(events.list(), reads, "{skip_referenced:?}");
    }
}

#[tokio::test]
async fn recovers_the_delegated_task_of_a_captured_run() {
    let fixture = Fixture::new();
    let threads = fixture.threads.clone();
    let inputs = fixture.inputs.clone();
    let executor = fixture.executor();
    let request = Request::CheckpointCapture {
        run_id: RUN.to_owned(),
        scope_id: "checkpoint-scope:capture".to_owned(),
    };
    executor.execute(effect(request), false).await.unwrap();
    assert_eq!(
        inputs.list(),
        [format!("finalize {THREAD} {RUN} checkpoint-scope:capture")]
    );
    assert_eq!(
        threads.recovered(),
        [Recovered {
            thread_id: THREAD.to_owned(),
            source_run_id: None,
            completed_run_id: Some(RUN.to_owned()),
        }]
    );
}

#[tokio::test]
async fn each_kind_of_one_call_passes_on_what_its_effect_carries() {
    let selection = json!({ "instanceId": "codex", "model": "gpt-5.4" });
    let title = json!({ "type": "regenerate" });
    let detach = DetachProviderSessionInput {
        provider_session_id: OLD_SESSION.to_owned(),
        thread_id: THREAD.to_owned(),
        detail: Some("The thread was archived.".to_owned()),
        revoke_mcp_credential: Some(true),
    };
    let apply_selection = ApplyModelSelectionInput {
        thread_id: THREAD.to_owned(),
        provider_session_id: OLD_SESSION.to_owned(),
        provider_thread_id: PROVIDER_THREAD.to_owned(),
        model_selection: serde_json::from_value(selection.clone()).unwrap(),
    };
    let apply_title = ApplyThreadTitleInput {
        thread_id: THREAD.to_owned(),
        title: "Recovery".to_owned(),
    };
    for (request, input) in [
        (
            Request::ProviderSessionDetach {
                provider_session_id: OLD_SESSION.to_owned(),
                detail: detach.detail.clone(),
                revoke_mcp_credential: Some(true),
            },
            format!("{detach:?}"),
        ),
        (
            Request::ProviderThreadDeleteNative {
                provider_instance_id: "codex".to_owned(),
                native_thread_id: "native-thread".to_owned(),
            },
            "delete codex native-thread".to_owned(),
        ),
        (
            Request::ProviderSessionApplyModelSelection {
                provider_session_id: OLD_SESSION.to_owned(),
                provider_thread_id: PROVIDER_THREAD.to_owned(),
                model_selection: selection,
            },
            format!("{apply_selection:?}"),
        ),
        (
            Request::ProviderSessionApplyThreadTitle {
                title: "Recovery".to_owned(),
            },
            format!("{apply_title:?}"),
        ),
        (
            Request::ScheduledTasksCleanup,
            format!("scheduled tasks {THREAD}"),
        ),
        (Request::PreviewCleanup, format!("previews {THREAD}")),
        (
            Request::ThreadTitleGenerate {
                kind: title.clone(),
            },
            format!("title {THREAD} command:executor {title}"),
        ),
        (
            Request::DelegatedTasksStop {
                reason: Some("The user stopped it.".to_owned()),
            },
            format!(
                "stop {THREAD} command:executor {:?}",
                Some("The user stopped it.")
            ),
        ),
    ] {
        let kind = request.type_name();
        let mut fixture = Fixture::new();
        let inputs = fixture.inputs.clone();
        fixture.resource_cleanup = layer(Arc::new(FailingOwners(inputs.clone())), String::new());
        let executor = fixture.executor();
        executor.execute(effect(request), false).await.unwrap();
        assert_eq!(inputs.list(), [input], "{kind}");
    }
}
