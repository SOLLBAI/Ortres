//! What Node still asks of the threads that ortresd runs. Node keeps reading them from the database
//! and leaves each write and each live session to ortresd (OrtresdThreads.ts).

use std::sync::Arc;

use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _, TryStreamExt as _};
use ortres_orchestration::command_output_hub::CommandOutputTarget;
use ortres_orchestration::event_sink::EventSinkWriteError;
use ortres_orchestration::event_sink::write_effect::{
    NativeThreadRef, UnlessNativeThreadOwned, WriteWithEffectsInput,
};
use ortres_orchestration::event_store::OrchestrationEventStore as _;
use ortres_orchestration::orchestrator::{
    AutoArmLimitRecovery, CancelDelegatedTaskInput, OrchestratorError, OrchestratorV2DispatchResult,
};
use ortres_orchestration::provider_session_manager::{
    ProviderSessionManagerV2Error, ProviderSessionManagerV2Shape as _,
    ProviderSessionReleaseReason, ReleaseProviderSessionInput,
};
use ortres_orchestration::runtime_layer::OrchestrationRuntime;
use ortres_orchestration::thread_management_service::StopWorkflowInput;
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::harness_sessions::HARNESS_SESSIONS;
use super::node_launches::is_launch_method;
use super::node_limit::limited;
use super::node_project_writes::{self, is_project_method};
use super::run::{self, RunningThreads};

const CALL: &str = "internal.orchestration.call";
const COMMITTED: &str = "internal.orchestration.committed";
const COMMAND_OUTPUT: &str = "internal.orchestration.commandOutput";
const PROMPT_SUGGESTION: &str = "internal.orchestration.promptSuggestion";
const WORKTREE_SETUP: &str = "internal.orchestration.worktreeSetup";

/// Commits that wait for Node are told in one go.
const COMMITTED_BATCH: usize = 256;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NativeThread {
    driver: String,
    provider_instance_id: String,
    app_thread_id: Option<String>,
    native_thread_ref: Option<NativeRef>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NativeRef {
    native_id: Option<String>,
}

impl From<NativeThread> for UnlessNativeThreadOwned {
    fn from(thread: NativeThread) -> Self {
        Self {
            driver: thread.driver,
            provider_instance_id: thread.provider_instance_id,
            app_thread_id: thread.app_thread_id,
            native_thread_ref: thread.native_thread_ref.map(|native| NativeThreadRef {
                native_id: native.native_id,
            }),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Write {
    unless_native_thread_owned: Option<NativeThread>,
    #[serde(default)]
    guard_pending_user_input_cancellations: bool,
    command_id: Option<String>,
    events: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArmLimitRecovery {
    command_id: String,
    thread_id: String,
    limit_recovery: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelDelegatedTask {
    parent_thread_id: String,
    task_id: String,
    command: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecoverDelegatedTask {
    thread_id: String,
    source_run_id: Option<String>,
    completed_run_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskResult {
    child_thread_id: String,
    task_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForceStop {
    thread_id: String,
    run_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StopWorkflow {
    thread_id: String,
    subagent_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Release {
    provider_session_id: String,
    reason: String,
    detail: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HarnessSession {
    instance_id: String,
    session_id: String,
}

/// What a call answers, or the error of Node's service as its schema encodes it.
pub(super) type Answer = Result<Value, Failure>;

pub(super) fn invalid(method: &str) -> Failure {
    Failure::Die(json!(format!("Invalid input for {CALL} {method}")))
}

pub(super) fn read<T: DeserializeOwned>(method: &str, input: Value) -> Result<T, Failure> {
    serde_json::from_value(input).map_err(|_| invalid(method))
}

pub(super) fn text(method: &str, input: &Value) -> Result<String, Failure> {
    let text = input.as_str().map(str::to_owned);
    text.ok_or_else(|| invalid(method))
}

fn refused(error: OrchestratorError) -> Failure {
    Failure::Fail(error.to_value())
}

fn session_failed(error: ProviderSessionManagerV2Error) -> Failure {
    Failure::Fail(error.to_cause().0)
}

fn write_failed(error: EventSinkWriteError) -> Failure {
    let mut fields = json!(error);
    fields["_tag"] = json!("EventSinkWriteError");
    Failure::Fail(fields)
}

pub(super) fn dispatched(result: OrchestratorV2DispatchResult) -> Value {
    json!({
        "sequence": result.sequence,
        "storedEvents": result.stored_events,
        "replayed": result.replayed,
    })
}

/// The writes that Node's importers still plan themselves.
async fn write(runtime: &OrchestrationRuntime, method: &str, input: Value) -> Answer {
    let sink = &runtime.stores.event_sink;
    let threads = &runtime.stores.thread_commands;
    match method {
        "write" => {
            let input: Write = read(method, input)?;
            let thread_id = input.events.first().and_then(|it| it["threadId"].as_str());
            let thread_id = thread_id.ok_or_else(|| invalid(method))?.to_owned();
            let written = sink.write(WriteWithEffectsInput {
                unless_native_thread_owned: input.unless_native_thread_owned.map(Into::into),
                guard_pending_user_input_cancellations: input
                    .guard_pending_user_input_cancellations,
                command_id: input.command_id,
                events: input.events,
                ..WriteWithEffectsInput::default()
            });
            let stored = threads.with_lock(thread_id, written).await;
            Ok(json!(stored.map_err(write_failed)?))
        }
        _ => Err(invalid(method)),
    }
}

async fn orchestrate(runtime: &OrchestrationRuntime, method: &str, input: Value) -> Answer {
    let orchestrator = &runtime.orchestrator;
    match method {
        "dispatch" => {
            let result = orchestrator.dispatch(&input).await;
            result.map(dispatched).map_err(refused)
        }
        "autoArmLimitRecovery" => {
            let input: ArmLimitRecovery = read(method, input)?;
            let recovery = AutoArmLimitRecovery {
                command_id: input.command_id,
                thread_id: input.thread_id,
                limit_recovery: input.limit_recovery,
            };
            let armed = orchestrator.auto_arm_limit_recovery(&recovery).await;
            armed.map(|()| Value::Null).map_err(refused)
        }
        "cancelDelegatedTask" => {
            let input: CancelDelegatedTask = read(method, input)?;
            let cancelled = orchestrator.cancel_delegated_task(CancelDelegatedTaskInput {
                parent_thread_id: &input.parent_thread_id,
                task_id: &input.task_id,
                command: &input.command,
                // Node stopped them before it asked.
                stop_descendants: Box::new(|_| async { Ok(()) }.boxed()),
            });
            cancelled.await.map(|()| Value::Null).map_err(refused)
        }
        "recoverDelegatedTask" => {
            let input: RecoverDelegatedTask = read(method, input)?;
            let recovered = orchestrator.recover_delegated_task(
                &input.thread_id,
                input.source_run_id.as_deref(),
                input.completed_run_id.as_deref(),
            );
            recovered.await.map(|()| Value::Null).map_err(refused)
        }
        "delegatedTaskResultPending" => {
            let input: TaskResult = read(method, input)?;
            let pending = orchestrator
                .delegated_task_result_pending(&input.child_thread_id, input.task_id.as_deref());
            pending.await.map(Value::Bool).map_err(refused)
        }
        "restartContinuationPending" => {
            let run_id = text(method, &input)?;
            let pending = orchestrator.restart_continuation_pending(&run_id).await;
            Ok(Value::Bool(pending))
        }
        "awaitRestartContinuation" => {
            let run_id = text(method, &input)?;
            orchestrator.await_restart_continuation(&run_id).await;
            Ok(Value::Null)
        }
        "forceStopThread" => {
            let input: ForceStop = read(method, input)?;
            let threads = &runtime.threads;
            let stopped = threads.force_stop_thread(&input.thread_id, input.run_id.as_deref());
            let stopped = stopped.await;
            stopped
                .map(|result| result.to_value())
                .map_err(|error| Failure::Fail(error.to_value()))
        }
        "stopWorkflow" => {
            let input: StopWorkflow = read(method, input)?;
            let input = StopWorkflowInput {
                thread_id: input.thread_id,
                subagent_id: input.subagent_id,
            };
            let stopped = runtime.threads.management().stop_workflow(&input).await;
            stopped
                .map(|()| Value::Null)
                .map_err(|error| Failure::Fail(error.to_value()))
        }
        "ensureTranscript" => {
            let thread_id = text(method, &input)?;
            let importer = &runtime.stores.legacy_importer;
            let imported = importer.ensure_transcript(&thread_id).await;
            imported.map(|summary| json!(summary)).map_err(|error| {
                let mut fields = json!(error);
                fields["_tag"] = json!("LegacyV1ThreadImportError");
                Failure::Fail(fields)
            })
        }
        _ => write(runtime, method, input).await,
    }
}

async fn call(threads: &RunningThreads, method: &str, input: Value) -> Answer {
    let sessions = &threads.runtime.provider_sessions;
    match method {
        "sessions.isLive" => Ok(Value::Bool(sessions.is_live(&text(method, &input)?))),
        "sessions.close" => {
            let closed = sessions.close(&text(method, &input)?).await;
            closed.map(|()| Value::Null).map_err(session_failed)
        }
        "sessions.closeInstance" => {
            let closed = sessions.close_instance(&text(method, &input)?).await;
            closed.map(|()| Value::Null).map_err(session_failed)
        }
        "sessions.release" => {
            let input: Release = read(method, input)?;
            let reason = ProviderSessionReleaseReason::parse(&input.reason);
            let released = sessions.release(ReleaseProviderSessionInput {
                provider_session_id: input.provider_session_id,
                reason: reason.ok_or_else(|| invalid(method))?,
                detail: input.detail,
            });
            released.await.map(|()| Value::Null).map_err(session_failed)
        }
        "sessions.harnessThread" => {
            let input: HarnessSession = read(method, input)?;
            let thread = HARNESS_SESSIONS.thread_of(&input.instance_id, &input.session_id);
            Ok(json!(thread))
        }
        "sessions.stillClosing" => {
            let instance_ids: Vec<String> = read(method, input)?;
            Ok(Value::Bool(sessions.is_closing_late(&instance_ids)))
        }
        "reactors.start" => {
            let started = threads.start_reactors().await;
            started
                .map(|()| Value::Null)
                .map_err(|error| Failure::Die(json!(error.to_string())))
        }
        "reactors.syncPullRequest" => {
            threads.sync_pull_request(&input).await;
            Ok(Value::Null)
        }
        _ if is_launch_method(method) => {
            let launches = &threads.launches;
            launches.call(&threads.runtime, method, input).await
        }
        _ if is_project_method(method) => {
            let events = &threads.runtime.stores.event_sink.events;
            node_project_writes::call(&threads.projects, events, method, input).await
        }
        _ => orchestrate(&threads.runtime, method, input).await,
    }
}

fn running() -> Result<Arc<RunningThreads>, Failure> {
    run::running().map_err(|error| Failure::Die(json!(error)))
}

/// The sequence of the last committed event, then again after each commit.
fn committed(threads: &RunningThreads) -> ChunkStream {
    let events = &threads.runtime.stores.event_sink.events;
    // Before the read, so that no commit falls between them.
    let commits = events.subscribe();
    let latest = events.latest_application_sequence();
    let latest = stream::once(async move {
        let latest = latest.await.map_err(Failure::Die)?;
        Ok(vec![json!(latest)])
    });
    let commits = stream::unfold(commits, |mut commits| async move {
        let event = commits.recv().await?;
        Some((event["sequence"].as_i64(), commits))
    });
    let commits = commits
        .ready_chunks(COMMITTED_BATCH)
        .map(|sequences| Ok(sequences.into_iter().flatten().max().map(Value::from)))
        .map_ok(|latest| latest.into_iter().collect());
    latest.chain(commits).boxed()
}

fn command_output(threads: &RunningThreads, target: CommandOutputTarget) -> ChunkStream {
    let frames = threads.runtime.stores.command_output.subscribe(target);
    frames
        .map(|frame| match frame {
            Ok(frame) => Ok(vec![json!(frame)]),
            Err(error) => Err(Failure::Fail(json!(error))),
        })
        .boxed()
}

fn prompt_suggestion(threads: &RunningThreads, thread_id: &str) -> ChunkStream {
    let suggestions: BoxStream<'static, Option<Value>> = threads
        .runtime
        .provider_sessions
        .subscribe_prompt_suggestion(thread_id);
    suggestions
        .map(|suggestion| Ok(vec![suggestion.unwrap_or(Value::Null)]))
        .boxed()
}

fn follow(open: impl FnOnce(&RunningThreads) -> Result<ChunkStream, Failure>) -> ChunkStream {
    match running().and_then(|threads| open(&threads)) {
        Ok(stream) => stream,
        Err(failure) => stream::once(async move { Err(failure) }).boxed(),
    }
}

pub fn routes(router: Router) -> Router {
    router
        .unary(CALL, |mut payload, _| {
            async move {
                let (input, limit) = (payload["input"].take(), payload["limit"].take());
                let method = payload["method"].as_str().unwrap_or_default().to_owned();
                let threads = running()?;
                // Its own task: a change that began goes on to its end when Node stops waiting.
                let called =
                    tokio::spawn(
                        async move { limited(&limit, call(&threads, &method, input)).await },
                    );
                let failed = |error: tokio::task::JoinError| Failure::Die(json!(error.to_string()));
                called.await.map_err(failed)?
            }
            .boxed()
        })
        .stream(COMMITTED, |_, _| follow(|threads| Ok(committed(threads))))
        .stream(COMMAND_OUTPUT, |payload, _| {
            follow(|threads| {
                let target = serde_json::from_value(payload);
                let target = target.map_err(|_| invalid(COMMAND_OUTPUT))?;
                Ok(command_output(threads, target))
            })
        })
        .stream(WORKTREE_SETUP, |payload, _| {
            follow(|threads| {
                let thread_id = text(WORKTREE_SETUP, &payload["threadId"])?;
                Ok(threads.launches.follow_setup(&thread_id))
            })
        })
        .stream(PROMPT_SUGGESTION, |payload, _| {
            follow(|threads| {
                let thread_id = text(PROMPT_SUGGESTION, &payload["threadId"])?;
                Ok(prompt_suggestion(threads, &thread_id))
            })
        })
}
