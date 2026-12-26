#![allow(dead_code)]
// `ProviderAdapterV2Error` is part of the adapter contract and is over the limit.
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/orchestration-v2/ProviderTurnStartService.ts`: takes a run from
//! `starting` to `running`. It opens the provider session, loads the native thread, moves history
//! that thread lacks into it, and hands the run to `RunExecutionService`.
//!
//! Records are encoded contract JSON. Every write before `running` is conditional on the run still
//! being `starting` with the same attempt, so a start that is dropped or overtaken leaves nothing
//! that the next one would not write again.

use std::collections::{HashMap, HashSet};
use std::fmt;

use futures::future::BoxFuture;
use ortres_provider::claude_session_runtime::{
    CLAUDE_PROVIDER, CLAUDE_QUERY_ENDED_BEFORE_TURN_DETAIL,
};
use ortres_provider::provider_failure::known_provider_failure_message;
use serde_json::{Value, json};

use crate::context_handoff_service::{ContextHandoffPrepareError, ProjectionStoreError};
use crate::orchestrator::helpers::{is_delivered_provider_turn, number, text};
use crate::run_execution_service::RunExecutionCause;
use crate::runtime_policy::RuntimePolicyV2Error;

mod deliver;
mod delivery_session;
mod has_pending_work;
mod inline_delivered_handoffs;
mod inputs;
mod legacy_input_run_ids;
mod run_controls;
mod select_inherited_background_items;
mod service;

pub use inputs::{
    ProviderTurnStartAuth, ProviderTurnStartInferenceServers, ProviderTurnStartLeases,
    ProviderTurnStartPositions, ProviderTurnStartProjections, ProviderTurnStartProjects,
    ProviderTurnStartProviders, ProviderTurnStartRecords, ProviderTurnStartRunExecution,
    ProviderTurnStartServices, ProviderTurnStartSetupScripts, ProviderTurnStartWorktrees,
    RecreatedWorktree, ServedContextWindow, SetupScriptCompletion, SetupScriptInput,
    StartedSetupScript, TryHandlePromptCommandInput, TurnStartContext,
};
pub use service::{ProviderTurnStartServiceV2, layer};

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProviderTurnStartError {
    pub run_id: String,
    pub cause: Option<RunExecutionCause>,
    /// With `root_node_id`: the attempt this start was for, which `failStartingRun` may settle.
    pub attempt_id: Option<String>,
    pub root_node_id: Option<String>,
}

impl ProviderTurnStartError {
    pub const TAG: &'static str = "ProviderTurnStartError";

    fn refused(run_id: &str, cause: String) -> Self {
        Self {
            run_id: run_id.to_owned(),
            cause: Some(RunExecutionCause(Value::String(cause))),
            ..Self::default()
        }
    }

    /// This error as the `cause` of another: its fields.
    pub fn to_cause(&self) -> RunExecutionCause {
        let mut fields = json!({ "_tag": Self::TAG, "runId": self.run_id });
        if let Some(RunExecutionCause(cause)) = &self.cause {
            fields["cause"] = cause.clone();
        }
        if let Some(attempt_id) = &self.attempt_id {
            fields["attemptId"] = json!(attempt_id);
        }
        if let Some(root_node_id) = &self.root_node_id {
            fields["rootNodeId"] = json!(root_node_id);
        }
        RunExecutionCause(fields)
    }
}

impl fmt::Display for ProviderTurnStartError {
    // The TypeScript error declares no message; its cause tells what went wrong.
    fn fmt(&self, _formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        Ok(())
    }
}

impl std::error::Error for ProviderTurnStartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.cause.as_ref()?)
    }
}

/// How a `start` ends that did not succeed.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderTurnStartExit {
    /// `Cause.hasInterruptsOnly`: the run stays `starting`, and restart recovery owns it.
    Interrupted,
    Failed(ProviderTurnStartError),
}

impl fmt::Display for ProviderTurnStartExit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Interrupted => formatter.write_str("All fibers interrupted without error."),
            Self::Failed(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ProviderTurnStartExit {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Interrupted => None,
            Self::Failed(error) => error.source(),
        }
    }
}

/// Missing execution records cannot be repaired by retrying a start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderTurnStartRunStateMissingError {
    pub run_id: String,
}

impl ProviderTurnStartRunStateMissingError {
    pub const TAG: &'static str = "ProviderTurnStartRunStateMissingError";
}

impl fmt::Display for ProviderTurnStartRunStateMissingError {
    fn fmt(&self, _formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        Ok(())
    }
}

impl std::error::Error for ProviderTurnStartRunStateMissingError {}

/// What `failStartingRun` fails with.
#[derive(Debug, Clone, PartialEq)]
pub enum FailStartingRunError {
    Start(ProviderTurnStartError),
    RunStateMissing(ProviderTurnStartRunStateMissingError),
}

impl fmt::Display for FailStartingRunError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Start(error) => error.fmt(formatter),
            Self::RunStateMissing(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for FailStartingRunError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Start(error) => error.source(),
            Self::RunStateMissing(_) => None,
        }
    }
}

/// `WorktreeSetupScriptFailedError`
#[derive(Debug, Clone, PartialEq, Eq)]
struct WorktreeSetupScriptFailedError {
    worktree_path: String,
    exit_code: Option<i64>,
}

impl fmt::Display for WorktreeSetupScriptFailedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Setup script exited with ")?;
        match self.exit_code {
            Some(exit_code) => write!(formatter, "{exit_code}")?,
            None => formatter.write_str("no exit code")?,
        }
        write!(formatter, " in '{}'.", self.worktree_path)
    }
}

impl std::error::Error for WorktreeSetupScriptFailedError {}

impl From<WorktreeSetupScriptFailedError> for RunExecutionCause {
    fn from(error: WorktreeSetupScriptFailedError) -> Self {
        Self(json!({
            "_tag": "WorktreeSetupScriptFailedError",
            "worktreePath": error.worktree_path,
            "exitCode": error.exit_code,
            "message": error.to_string(),
        }))
    }
}

impl From<ProviderTurnStartError> for RunExecutionCause {
    fn from(error: ProviderTurnStartError) -> Self {
        error.to_cause()
    }
}

impl From<ContextHandoffPrepareError> for RunExecutionCause {
    fn from(error: ContextHandoffPrepareError) -> Self {
        let mut fields = json!({
            "_tag": "ContextHandoffPrepareError",
            "threadId": error.thread_id,
            "targetRunId": error.target_run_id,
            "fromProviderThreadIds": error.from_provider_thread_ids,
            "toProviderThreadId": error.to_provider_thread_id,
            "message": error.to_string(),
        });
        if let Some(cause) = error.cause {
            fields["cause"] = json!(cause);
        }
        Self(fields)
    }
}

impl From<ProjectionStoreError> for RunExecutionCause {
    fn from(error: ProjectionStoreError) -> Self {
        Self(match error {
            ProjectionStoreError::ThreadNotFound { thread_id } => json!({
                "_tag": "ProjectionStoreThreadNotFoundError",
                "message": format!("No orchestration projection exists for thread {thread_id}."),
                "threadId": thread_id,
            }),
            ProjectionStoreError::Other { cause } => {
                json!({ "_tag": "ProjectionStoreReadError", "message": cause })
            }
        })
    }
}

impl From<RuntimePolicyV2Error> for RunExecutionCause {
    fn from(error: RuntimePolicyV2Error) -> Self {
        let message = error.to_string();
        let mut fields = json!({ "_tag": error.tag() });
        match error {
            RuntimePolicyV2Error::Resolve {
                project_id,
                provider_instance_id,
                cause,
            } => {
                fields["projectId"] = json!(project_id);
                fields["providerInstanceId"] = json!(provider_instance_id);
                if let Some(cause) = cause {
                    fields["cause"] = json!(cause);
                }
            }
            RuntimePolicyV2Error::AboveCeiling {
                thread_id,
                runtime_mode,
                max_runtime_mode,
                organization,
            } => {
                fields["threadId"] = json!(thread_id);
                fields["runtimeMode"] = json!(runtime_mode);
                fields["maxRuntimeMode"] = json!(max_runtime_mode);
                fields["organization"] = json!(organization);
            }
        }
        fields["message"] = json!(message);
        Self(fields)
    }
}

/// What ends a step early. An interrupt is never settled, retried or wrapped in another error.
#[derive(Debug, Clone, PartialEq)]
enum Stop {
    Interrupted,
    Failed(RunExecutionCause),
}

impl<E: Into<RunExecutionCause>> From<E> for Stop {
    fn from(error: E) -> Self {
        let cause = error.into();
        if text(&cause.0, "_tag") == Some("InterruptError") {
            Self::Interrupted
        } else {
            Self::Failed(cause)
        }
    }
}

impl Stop {
    /// `Effect.result`: the failure of a step, or its interrupt, which passes on.
    fn failure(self) -> Result<RunExecutionCause, Self> {
        match self {
            Self::Interrupted => Err(self),
            Self::Failed(cause) => Ok(cause),
        }
    }
}

/// `Effect.result`: the outer error is an interrupt.
fn settled<T, E: Into<Stop>>(result: Result<T, E>) -> Result<Result<T, RunExecutionCause>, Stop> {
    match result {
        Ok(value) => Ok(Ok(value)),
        Err(error) => error.into().failure().map(Err),
    }
}

/// Runs that ended without completing: their provider turn may still project as running.
fn is_non_completing_terminal_run_status(status: Option<&str>) -> bool {
    matches!(
        status,
        Some("failed" | "interrupted" | "cancelled" | "rolled_back")
    )
}

/// A provider turn that still projects as running, and the run it was for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AbandonedProviderTurn<'a> {
    pub turn: &'a Value,
    pub run: &'a Value,
}

/// The records [`abandoned_provider_turns`] reads.
#[derive(Debug, Clone, Copy)]
pub struct AbandonedProviderTurnsInput<'a> {
    pub runs: &'a [Value],
    pub attempts: &'a [Value],
    pub provider_turns: &'a [Value],
}

pub fn abandoned_provider_turns<'a>(
    projection: AbandonedProviderTurnsInput<'a>,
    run_ordinal: i64,
    provider_thread_id: &str,
) -> Vec<AbandonedProviderTurn<'a>> {
    let mut attempts_by_run: HashMap<&str, Vec<&str>> = HashMap::new();
    for attempt in projection.attempts {
        if let (Some(run_id), Some(id)) = (text(attempt, "runId"), text(attempt, "id")) {
            attempts_by_run.entry(run_id).or_default().push(id);
        }
    }
    let mut abandoned_runs: HashMap<&str, &Value> = HashMap::new();
    for previous in projection.runs {
        if number(previous, "ordinal") >= run_ordinal
            || text(previous, "providerThreadId") != Some(provider_thread_id)
            || !is_non_completing_terminal_run_status(text(previous, "status"))
        {
            continue;
        }
        if let Some(active) = text(previous, "activeAttemptId") {
            abandoned_runs.insert(active, previous);
        }
        let attempts = text(previous, "id").and_then(|id| attempts_by_run.get(id));
        for attempt in attempts.into_iter().flatten() {
            abandoned_runs.insert(attempt, previous);
        }
    }
    (projection.provider_turns.iter())
        .filter(|turn| {
            text(turn, "providerThreadId") == Some(provider_thread_id)
                && text(turn, "status") == Some("running")
        })
        .filter_map(|turn| {
            let run = *abandoned_runs.get(text(turn, "runAttemptId")?)?;
            Some(AbandonedProviderTurn { turn, run })
        })
        .collect()
}

/// Claude refuses these before it reads the prompt: replacing a process running background work,
/// launch arguments whose appended system prompt or settings cannot be read, or MCP registration
/// that never answers while the query opens. A query that ends before the turn attaches (such as a
/// rejected resume point) never received the prompt either.
const PROMPT_REFUSAL_TAGS: [&str; 5] = [
    "ClaudeBackgroundWorkBlocksQueryReplacementError",
    "ClaudeAppendSystemPromptFileError",
    "ClaudeAppendSystemPromptMissingValueError",
    "ClaudeSettingsLaunchArgError",
    "ClaudeMcpRegistrationTimeoutError",
];

/// The provider may have acted on a request it never answered, so a retry could duplicate it.
const OUTCOME_UNKNOWN_TAGS: [&str; 1] = ["CodexAppServerUnresponsiveError"];

/// An error and its nested causes, outermost first.
fn cause_chain(error: &Value) -> impl Iterator<Item = &Value> {
    std::iter::successors(Some(error), |link| link.get("cause"))
}

/// `refusedBeforePrompt`: the provider never read the prompt, so it may be sent again.
fn refused_before_prompt(error: &Value) -> bool {
    cause_chain(error).any(|link| match text(link, "_tag") {
        Some("ProviderAdapterTurnStartError") => link["refusedBeforePrompt"] == true,
        Some("ProviderAdapterProtocolError") => {
            text(link, "driver") == Some(CLAUDE_PROVIDER)
                && text(link, "detail") == Some(CLAUDE_QUERY_ENDED_BEFORE_TURN_DETAIL)
        }
        Some(tag) => PROMPT_REFUSAL_TAGS.contains(&tag),
        None => false,
    })
}

/// `outcomeUnknown`: a second request could make the provider do the work twice.
fn outcome_unknown(error: &Value) -> bool {
    cause_chain(error)
        .any(|link| text(link, "_tag").is_some_and(|tag| OUTCOME_UNKNOWN_TAGS.contains(&tag)))
}

/// `new Map(rows.map((row) => [row.id, row]))`
fn by_id(rows: &[Value]) -> HashMap<&str, &Value> {
    (rows.iter())
        .filter_map(|row| Some((text(row, "id")?, row)))
        .collect()
}

/// `nativeThreadRef?.nativeId`
fn native_id(provider_thread: &Value) -> Option<&str> {
    text(&provider_thread["nativeThreadRef"], "nativeId")
}

/// `handoff.delivery?.nativeThreadId`
fn delivery_native_id(handoff: &Value) -> Option<&str> {
    text(&handoff["delivery"], "nativeThreadId")
}

/// Whether a non-truncating provider's native session lost the conversation kept before `run`.
/// Rollback resets it: the newest accepted turn was rolled back (works without legacy-missing
/// native ids) or ran under another native id (rollback of runs the provider never accepted).
fn native_session_misses_kept_turns(
    projection: &TurnStartContext,
    provider_thread: &Value,
    run: &Value,
) -> bool {
    let records = &projection.records;
    let Some(native_id) = native_id(provider_thread) else {
        return false;
    };
    let provider_thread_id = text(provider_thread, "id");
    let accepted_attempt_ids: HashSet<&str> = (records.provider_turns.iter())
        .filter(|turn| is_delivered_provider_turn(turn))
        .filter_map(|turn| text(turn, "runAttemptId"))
        .collect();
    let accepted: Vec<&Value> = (records.attempts.iter())
        .filter(|attempt| text(attempt, "id").is_some_and(|id| accepted_attempt_ids.contains(id)))
        .collect();
    let runs_by_id = by_id(&records.runs);
    let run_of = |attempt: &Value| runs_by_id.get(text(attempt, "runId")?).copied();
    let position = |attempt: &Value| {
        let ordinal = run_of(attempt).map_or(0, |run| number(run, "ordinal"));
        (ordinal, number(attempt, "attemptOrdinal"))
    };
    // `max_by_key` takes the last of equals, as sorting and `at(-1)` do.
    let newest = (accepted.iter())
        .filter(|attempt| text(attempt, "providerThreadId") == provider_thread_id)
        .max_by_key(|attempt| position(attempt));
    let Some(newest) = newest else {
        return false;
    };
    let is_rolled_back = |run: &Value| text(run, "status") == Some("rolled_back");
    let thread = &records.thread;
    // Inherited fork history is kept even when every local run was rolled back.
    let keeps_history = (text(&thread["forkedFrom"], "type") == Some("run")
        && thread["lineage"]["sideChat"] != true)
        || accepted.iter().any(|attempt| {
            run_of(attempt).is_some_and(|source| {
                number(source, "ordinal") < number(run, "ordinal") && !is_rolled_back(source)
            })
        });
    keeps_history
        && (run_of(newest).is_some_and(is_rolled_back)
            || text(newest, "nativeThreadId").is_some_and(|id| id != native_id))
        && !records.context_handoffs.iter().any(|handoff| {
            text(handoff, "toProviderThreadId") == provider_thread_id
                && delivery_native_id(handoff) == Some(native_id)
                && text(&handoff["delivery"], "status") != Some("pending")
        })
}

const RESUME_PROMPT: &str = "Continue where you left off.";

const START_GAVE_UP_MESSAGE: &str = "Ortres could not start this turn. Send the message again; if it keeps failing, check the server logs.";

/// `startFailureMessage`
fn start_failure_message(error: &Value) -> String {
    if let Some(known) = known_provider_failure_message(Some(error)) {
        return known;
    }
    let nested = error
        .get("cause")
        .and_then(|cause| cause.as_str().or_else(|| text(cause, "message")));
    (nested.or_else(|| text(error, "message")))
        .unwrap_or_default()
        .to_owned()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderTurnStartInput {
    pub thread_id: String,
    pub run_id: String,
    /// The effect worker calls again after a failure, so a failure is not the run's end yet.
    pub will_retry: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FailStartingRunInput {
    pub thread_id: String,
    pub run_id: String,
    pub attempt_id: String,
    pub root_node_id: String,
}

/// `ProviderTurnStartServiceV2Shape`. Dropping a returned future interrupts it.
pub trait ProviderTurnStartServiceV2Shape: Send + Sync {
    /// Answers when the provider turn it started has ended.
    fn start(
        &self,
        input: ProviderTurnStartInput,
    ) -> BoxFuture<'_, Result<(), ProviderTurnStartExit>>;

    /// Settles a run whose starts are spent, unless something else took it over.
    fn fail_starting_run(
        &self,
        input: FailStartingRunInput,
    ) -> BoxFuture<'_, Result<(), FailStartingRunError>>;
}
