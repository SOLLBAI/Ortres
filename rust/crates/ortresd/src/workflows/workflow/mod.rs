#![allow(dead_code)]

//! Port of `apps/server/src/workflows/workflow.ts`: the primitives a workflow's body is written
//! with. A body is replayed after a restart, so anything that touches the world goes through
//! `step`; these are all a body may use.
//!
//! This is the server's half. The TypeScript server evaluates a workflow file in its own process,
//! where a schema, a body and a step's code are JavaScript values. Whoever runs a file for this
//! server hands each of them over as a [`Codec`] or a closure, and the engine that journals the run
//! as a [`WorkflowInstance`]. The options of `wait` and `workflow` come typed, so it is also what
//! refuses an option they do not take, an extra argument of `title` or `tags`, and a version that is
//! not whole.

pub mod ask_kinds;
pub mod sleep;

use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_orchestration::sql_client::Clock;
use ortres_shared::js_json;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::host::wire::error_value;
use super::options::check_options;
use super::step_services::{InFlight, InStep};
use super::workflow_forge::WorkflowForgeError;
use super::workflow_store::{WorkflowStore, detail_cut};
use super::workflows::{WorkflowError, WorkflowInputError};
use crate::pull_request::pull_request_service::pull_request_merge_event::Sleep;
use ask_kinds::END_STEP;

#[cfg(test)]
pub(super) mod tests;

/// A step that could not be completed. Its run is paused until someone resumes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepFailed {
    pub step: String,
    pub reason: String,
}

impl fmt::Display for StepFailed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.step, self.reason)
    }
}

/// The workflow's own decision to end without a result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowStop {
    pub reason: String,
    /// The run was never for this workflow to do, which lists leave out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<bool>,
}

/// Why a body, or the code of a step, broke. An interrupted one is dropped and has no cause.
#[derive(Clone, PartialEq)]
pub enum Cause {
    StepFailed(StepFailed),
    WorkflowStop(WorkflowStop),
    /// Any other error a step's code failed with, as its fields. A `retry` tries these again.
    Fail(Value),
    /// A mistake in the file or a fault of the server, as its fields. Nothing tries it again.
    Die(Value),
}

impl Cause {
    /// A defect with this message.
    pub fn die(message: impl Into<String>) -> Self {
        Self::Die(json!({ "message": message.into() }))
    }

    /// `findRecoverableError`: whether a retry looks at it.
    fn is_failure(&self) -> bool {
        !matches!(self, Self::Die(_))
    }
}

/// Only what a person is told: an error's other fields may hold what a step was given.
impl fmt::Debug for Cause {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("Cause").field(&text(self)).finish()
    }
}

impl From<rusqlite::Error> for Cause {
    fn from(error: rusqlite::Error) -> Self {
        Self::die(error.to_string())
    }
}

impl From<WorkflowError> for Cause {
    fn from(error: WorkflowError) -> Self {
        if let WorkflowError::Broke(message) = error {
            return Self::die(message);
        }
        let mut value = error_value(&error);
        value["message"] = json!(error.message());
        Self::Fail(value)
    }
}

impl From<WorkflowInputError> for Cause {
    fn from(error: WorkflowInputError) -> Self {
        WorkflowError::from(error).into()
    }
}

impl From<WorkflowForgeError> for Cause {
    fn from(error: WorkflowForgeError) -> Self {
        Self::Fail(json!({ "_tag": "WorkflowForgeError", "reason": error.reason }))
    }
}

/// What a value does not fit, with where: `SchemaError`, whose text names the class first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaError {
    pub message: String,
}

impl fmt::Display for SchemaError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "SchemaError({})", self.message)
    }
}

/// Says what was expected and not what came, as the TypeScript does: serde quotes the value, which
/// may be a secret, and this text is kept with the run and shown.
impl From<serde_json::Error> for SchemaError {
    fn from(error: serde_json::Error) -> Self {
        let said = error.to_string();
        let message = match said.rsplit_once(", expected ") {
            Some((_, expected)) => format!("Expected {expected}"),
            None => said,
        };
        Self { message }
    }
}

impl From<SchemaError> for Cause {
    fn from(error: SchemaError) -> Self {
        Self::die(error.message)
    }
}

type Encode<A> = Arc<dyn Fn(&A) -> Result<Value, SchemaError> + Send + Sync>;
type Decode<A> = Arc<dyn Fn(&Value) -> Result<A, SchemaError> + Send + Sync>;

/// `Schema.toCodecJson(schema)`: how a value is written as JSON and read back.
pub struct Codec<A> {
    encode: Encode<A>,
    decode: Decode<A>,
}

impl<A> Clone for Codec<A> {
    fn clone(&self) -> Self {
        Self {
            encode: Arc::clone(&self.encode),
            decode: Arc::clone(&self.decode),
        }
    }
}

impl<A> Codec<A> {
    pub fn new(
        encode: impl Fn(&A) -> Result<Value, SchemaError> + Send + Sync + 'static,
        decode: impl Fn(&Value) -> Result<A, SchemaError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            encode: Arc::new(encode),
            decode: Arc::new(decode),
        }
    }

    pub fn encode(&self, value: &A) -> Result<Value, SchemaError> {
        (self.encode)(value)
    }

    pub fn decode(&self, value: &Value) -> Result<A, SchemaError> {
        (self.decode)(value)
    }
}

/// The codec of a type this server defines itself, read and written by serde.
pub(super) fn codec_of<A: Serialize + DeserializeOwned + 'static>() -> Codec<A> {
    Codec::new(
        |value| Ok(serde_json::to_value(value)?),
        |value| Ok(A::deserialize(value)?),
    )
}

/// What a workflow without `returns` returns: any JSON value, with null for nothing.
pub static ANY_JSON: LazyLock<Codec<Value>> =
    LazyLock::new(|| Codec::new(|value: &Value| Ok(value.clone()), |value| Ok(value.clone())));

/// What the body asks of the engine that journals its run (`effect/workflow`). The engine runs a
/// body from its start each time the run goes on. Where a body has to stop, because an activity
/// failed or a value has not come, the future here never resolves: the engine drops the body and
/// starts it over once there is something new.
pub trait WorkflowInstance: Send + Sync {
    /// `Activity.make({ name, execute })`. The first success is stored under `name`, and from then
    /// on comes back without running `execute`. A failure is not stored: the run is suspended, and
    /// `execute` runs again when someone resumes it. The engine drives `execute` to its end even
    /// when the body is dropped meanwhile, and does not poll it when it has the result.
    fn activity(
        &self,
        name: &str,
        execute: BoxFuture<'static, Result<Value, Cause>>,
    ) -> BoxFuture<'static, Value>;

    /// `DurableDeferred.token`: what names this run's `deferred` to whoever has its value.
    fn deferred_token(&self, deferred: &str) -> String;

    /// `DurableDeferred.await`: its value, once it has one.
    fn deferred_await(&self, deferred: &str) -> BoxFuture<'static, Value>;

    /// `DurableDeferred.succeed`. The first value stays.
    fn deferred_succeed(&self, token: &str, value: Value) -> BoxFuture<'static, Result<(), Cause>>;

    /// `DurableClock.sleep` with `inMemoryThreshold: 0`. When it wakes is stored the first time, so
    /// a restart does not start the sleep over.
    fn clock_sleep(&self, name: &str, duration: Duration) -> BoxFuture<'static, ()>;

    // A body in another process decides itself when nothing in it can go on, so it is told that
    // something has not come, and then says that it stopped.

    /// [`Self::activity`], and nothing once it failed.
    fn activity_result(
        &self,
        name: &str,
        execute: BoxFuture<'static, Result<Value, Cause>>,
    ) -> BoxFuture<'static, Option<Value>> {
        self.activity(name, execute).map(Some).boxed()
    }

    /// [`Self::deferred_await`]'s value, if it has come.
    fn deferred_result(&self, deferred: &str) -> BoxFuture<'static, Option<Value>> {
        self.deferred_await(deferred).map(Some).boxed()
    }

    /// Whether [`Self::clock_sleep`] is over.
    fn clock_result(&self, name: &str, duration: Duration) -> BoxFuture<'static, bool> {
        self.clock_sleep(name, duration).map(|()| true).boxed()
    }

    /// Ends the pass until there is something new.
    fn suspend(&self) -> BoxFuture<'static, ()> {
        std::future::pending().boxed()
    }
}

/// What the primitives need from the run they are called in.
#[derive(Clone)]
pub struct RunContext {
    pub run_id: String,
    pub workflow: String,
    pub store: WorkflowStore,
    /// Names used so far in this pass over the body: two steps with one name would share a result.
    pub names: Arc<Mutex<HashSet<String>>>,
    /// What the code of the step of this name may use.
    pub for_step: Arc<dyn Fn(&str) -> InStep + Send + Sync>,
    /// The steps running now, which a cancelled run's cleanup waits for.
    pub in_flight: InFlight,
    /// Have the engine see the agent turn behind the open wait of this name through, and wake it.
    pub watch_turn: Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), Cause>> + Send + Sync>,
    /// Take a slot in a named pool of this workflow; dropping the ticket frees it.
    pub pool: Arc<
        dyn Fn(String) -> BoxFuture<'static, Result<super::step_services::PoolTicket, Cause>>
            + Send
            + Sync,
    >,
    pub instance: Arc<dyn WorkflowInstance>,
    pub clock: Clock,
    /// Waits between the tries of a step.
    pub sleep: Sleep,
}

/// Takes `name` for one step of the run. Step results and the step list are both kept by name.
pub fn claim(run: &RunContext, name: &str, cleanup: bool) -> Result<(), Cause> {
    let workflow = &run.workflow;
    // The cleanup step's name is its own, or a body step would take it and cleanup never run.
    if name == END_STEP && !cleanup {
        return Err(Cause::die(format!(
            "\"{END_STEP}\" is the name of workflow {workflow}'s cleanup step. Name this step something else."
        )));
    }
    let mut names = run.names.lock().unwrap_or_else(PoisonError::into_inner);
    if !names.insert(name.to_owned()) {
        return Err(Cause::die(format!(
            "Two steps in workflow {workflow} are named \"{name}\". Names are unique in a run."
        )));
    }
    Ok(())
}

/// `text` of an error's fields: one line for a person, with what caused it when the error only
/// wraps something.
fn text_of(error: &Value) -> String {
    let fields = match error {
        Value::String(error) => return detail_cut(error).to_owned(),
        Value::Object(fields) => Some(fields),
        Value::Array(_) => None,
        Value::Null | Value::Bool(_) | Value::Number(_) => {
            return js_json::stringify(error).unwrap_or_default();
        }
    };
    let field = |name: &str| fields.and_then(|fields| fields.get(name));
    let message = field("message")
        .and_then(Value::as_str)
        .filter(|message| !message.is_empty())
        .or_else(|| field("reason").and_then(Value::as_str))
        .unwrap_or("Unknown error");
    match field("cause") {
        None => detail_cut(message).to_owned(),
        Some(cause) => detail_cut(&format!("{message}: {}", text_of(cause))).to_owned(),
    }
}

/// An error as one line for a person, with what caused it when the error only wraps something.
pub fn text(error: &Cause) -> String {
    match error {
        Cause::StepFailed(failed) => detail_cut(&failed.to_string()).to_owned(),
        Cause::WorkflowStop(stop) => detail_cut(&stop.reason).to_owned(),
        Cause::Fail(error) | Cause::Die(error) => text_of(error),
    }
}

/// One journaled action of the step `name`: it happens once, and a replay returns what it stored.
/// A failure marks the step failed and pauses the run here; resuming the run executes it again.
/// `held` when the run then waits for a person, not for `resumeAfter`.
pub async fn journaled<A: Send + 'static>(
    run: &RunContext,
    name: &str,
    action: &str,
    returns: &Codec<A>,
    execute: impl Future<Output = Result<A, Cause>> + Send + 'static,
    held: bool,
) -> Result<A, Cause> {
    let journal = {
        let (run, name, returns) = (run.clone(), name.to_owned(), returns.clone());
        async move {
            let ran = run.in_flight.track(&run.run_id, execute).await;
            // A result the journal cannot store is this step's failure, found before it is
            // journaled.
            let cause = match ran.and_then(|value| Ok(returns.encode(&value)?)) {
                Ok(stored) => return Ok(stored),
                Err(cause) => cause,
            };
            // Also a step that dies: left as a defect the engine would park the run without a word.
            let failed = StepFailed {
                step: name,
                reason: text(&cause),
            };
            let (store, run_id) = (&run.store, &run.run_id);
            store
                .step_ended(run_id, &failed.step, "failed", Some(&failed.reason))
                .await?;
            store
                .run_paused(run_id, &failed.to_string(), Some(held))
                .await?;
            Err(Cause::StepFailed(failed))
        }
    };
    let stored = run.instance.activity(action, journal.boxed()).await;
    Ok(returns.decode(&stored)?)
}

/// How a run ended. Only an invoked run is told of `Cancelled`, by the engine that cancelled it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EndOutcome {
    Completed,
    Stopped,
    Skipped,
    Cancelled,
}

/// How an invoked run ended, as its parent's wait receives it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ChildEnd {
    pub outcome: EndOutcome,
    pub value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// How long to rest before each new try, counted from 1, and nothing once there is to be none.
pub type RetrySchedule = Arc<dyn Fn(u32) -> Option<Duration> + Send + Sync>;

#[derive(Clone)]
pub struct StepRetry {
    /// How many more times to try before the run is paused.
    pub times: u32,
    /// Without one, a new try follows at once.
    pub schedule: Option<RetrySchedule>,
}

/// Once, unless asked: a step that posts or merges must not do it again after a lost reply.
const DEFAULT_RETRY: StepRetry = StepRetry {
    times: 0,
    schedule: None,
};

/// Refuses an option `step` or `step.try` does not take, in the options as the file wrote them.
pub fn check_step_options(what: &str, options: &Value) -> Result<(), String> {
    check_options(what, Some(options), &["returns", "retry", "pool"])?;
    check_options(
        &format!("{what}'s retry"),
        options.get("retry"),
        &["times", "schedule"],
    )?;
    if let Some(pool) = options.get("pool") {
        let valid = pool.as_str().is_some_and(|pool| !pool.trim().is_empty());
        if !valid {
            return Err(format!(
                "{what}'s pool is the name of a pool the workflow declares, as in pool: \"browser\"."
            ));
        }
    }
    Ok(())
}

pub struct StepOptions<A> {
    pub returns: Codec<A>,
    pub retry: Option<StepRetry>,
    /// The workflow pool this step takes a slot from while it runs.
    pub pool: Option<String>,
}

/// What a step does, called once per try.
pub type StepCode<A> = Arc<dyn Fn(InStep) -> BoxFuture<'static, Result<A, Cause>> + Send + Sync>;

/// How `step.try` ended: its value, or why it failed once its retries were used up.
#[derive(Clone, PartialEq)]
pub enum StepAttempt<A> {
    Done { value: A },
    Failed { reason: String },
}

fn attempt_of<A: 'static>(returns: Codec<A>) -> Codec<StepAttempt<A>> {
    #[derive(Deserialize)]
    #[serde(tag = "outcome", rename_all = "lowercase")]
    enum Stored {
        Done { value: Value },
        Failed { reason: String },
    }
    let written = returns.clone();
    Codec::new(
        move |attempt: &StepAttempt<A>| {
            Ok(match attempt {
                StepAttempt::Done { value } => {
                    json!({ "outcome": "done", "value": written.encode(value)? })
                }
                StepAttempt::Failed { reason } => json!({ "outcome": "failed", "reason": reason }),
            })
        },
        move |stored| {
            Ok(match Stored::deserialize(stored)? {
                Stored::Done { value } => StepAttempt::Done {
                    value: returns.decode(&value)?,
                },
                Stored::Failed { reason } => StepAttempt::Failed { reason },
            })
        },
    )
}

/// Do something once per run. The result is stored, and a replay returns the stored result.
///
/// A failure is retried by `retry`, then pauses the run at this step: resuming the run runs the
/// step again. Nothing in the body can catch that. For a failure the workflow decides about, use
/// [`step_try`].
pub async fn step<A: Send + 'static>(
    run: &RunContext,
    name: &str,
    options: StepOptions<A>,
    code: StepCode<A>,
) -> Result<A, Cause> {
    claim(run, name, false)?;
    step_as(run, name, options, code, |tried| tried).await
}

/// `step.try`: as `step`, but a failure left after the retries comes back with the reason.
pub async fn step_try<A: Send + 'static>(
    run: &RunContext,
    name: &str,
    options: StepOptions<A>,
    code: StepCode<A>,
) -> Result<StepAttempt<A>, Cause> {
    claim(run, name, false)?;
    let options = StepOptions {
        returns: attempt_of(options.returns),
        retry: options.retry,
        pool: options.pool,
    };
    let settle = |tried: Result<A, Cause>| {
        Ok(match tried {
            Ok(value) => StepAttempt::Done { value },
            Err(cause) => StepAttempt::Failed {
                reason: text(&cause),
            },
        })
    };
    step_as(run, name, options, code, settle).await
}

/// `settle` is what the step makes of its tries: their value, or their failure.
async fn step_as<A: Send + 'static, X: Send + 'static>(
    run: &RunContext,
    name: &str,
    options: StepOptions<A>,
    code: StepCode<X>,
    settle: impl FnOnce(Result<X, Cause>) -> Result<A, Cause> + Send + 'static,
) -> Result<A, Cause> {
    let StepOptions {
        returns,
        retry,
        pool,
    } = options;
    let execute = {
        let (run, name, returns) = (run.clone(), name.to_owned(), returns.clone());
        async move {
            let _slot = match &pool {
                Some(pool) => Some((run.pool)(pool.clone()).await?),
                None => None,
            };
            let retry = retry.unwrap_or(DEFAULT_RETRY);
            let value = settle(tries(&run, &name, &retry, &code).await)?;
            // A value that does not encode fails the step, so it is never marked done first.
            let kept = returns.encode(&value)?;
            let (store, run_id) = (&run.store, &run.run_id);
            store.step_ended(run_id, &name, "completed", None).await?;
            // For a person reading the run.
            store.step_result(run_id, &name, &kept, None).await?;
            Ok(value)
        }
    };
    let action = format!("step/{name}");
    journaled(run, name, &action, &returns, execute, false).await
}

/// Each try has its own services, so a retry numbers its signals from the start again, and counts
/// as an attempt.
async fn tries<X>(
    run: &RunContext,
    name: &str,
    retry: &StepRetry,
    code: &StepCode<X>,
) -> Result<X, Cause> {
    let mut retried = 0;
    loop {
        run.store.step_started(&run.run_id, name, "step").await?;
        let tried = code((run.for_step)(name)).await;
        let again = match &tried {
            Err(cause) => cause.is_failure() && retried < retry.times,
            Ok(_) => false,
        };
        if !again {
            return tried;
        }
        retried += 1;
        if let Some(schedule) = &retry.schedule {
            let Some(rest) = schedule(retried) else {
                return tried;
            };
            (run.sleep)(rest).await;
        }
    }
}
