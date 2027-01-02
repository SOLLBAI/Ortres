#![allow(dead_code)]

//! Port of `apps/server/src/workflows/stepServices.ts`: what a step's own code may use besides
//! plain code: state shared between runs, and a way to wake a run that waits. Both touch the
//! world, so they are for inside `step` and `onEnd`.

pub mod entry;

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use ortres_orchestration::sql_client::{Clock, SqlClient};
use ortres_provider::provider_failure::encode_uri_component;
use rusqlite::params;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::run_references::step_references;
use super::workflow::Cause;
use super::workflow_forge::WorkflowForge;
use super::workflow_store::{WorkflowStore, format_iso};
use super::workflows::{
    SignalAddress, SignalOptions, SignalOutcome, StartOptions, StartResult, WorkflowInputError,
    WrittenText,
};

pub use super::workflow_store::RunsWhere as RunFilter;

#[cfg(test)]
mod tests;

/// The shared store as rows of JSON text. `entry` puts schemas on top.
#[derive(Clone)]
pub struct KeyValues {
    sql: SqlClient,
    clock: Clock,
}

/// `layerKeyValues`.
pub fn layer_key_values(sql: SqlClient, clock: Clock) -> KeyValues {
    KeyValues { sql, clock }
}

impl KeyValues {
    pub async fn get(&self, key: &str) -> rusqlite::Result<Option<String>> {
        self.sql
            .run(|connection| {
                connection
                    .prepare("SELECT value_json FROM workflow_store WHERE key = ?")?
                    .query_map(params![key], |row| row.get("value_json"))?
                    .next()
                    .transpose()
            })
            .await
    }

    pub async fn set(&self, key: &str, value_json: &str) -> rusqlite::Result<()> {
        let at = format_iso((self.clock)())?;
        self.sql
            .run(|connection| {
                connection.execute(
                    "
          INSERT INTO workflow_store (key, value_json, updated_at)
          VALUES (?, ?, ?)
          ON CONFLICT (key) DO UPDATE
          SET value_json = excluded.value_json, updated_at = excluded.updated_at
        ",
                    params![key, value_json, at],
                )
            })
            .await?;
        Ok(())
    }

    pub async fn delete(&self, key: &str) -> rusqlite::Result<()> {
        self.sql
            .run(|connection| {
                connection.execute("DELETE FROM workflow_store WHERE key = ?", params![key])
            })
            .await?;
        Ok(())
    }

    /// Every key that starts with `prefix`, in key order, each with its JSON text.
    pub async fn list(&self, prefix: &str) -> rusqlite::Result<Vec<(String, String)>> {
        // LIKE would read `%` and `_` in a prefix as patterns; a range does not.
        let after = format!("{prefix}\u{10FFFF}");
        self.sql
            .run(|connection| {
                connection
                    .prepare(
                        "
          SELECT key, value_json FROM workflow_store
          WHERE key >= ? AND key < ? ORDER BY key
        ",
                    )?
                    .query_map(params![prefix, after], |row| {
                        Ok((row.get("key")?, row.get("value_json")?))
                    })?
                    .collect()
            })
            .await
    }

    pub async fn transaction<T, E: From<rusqlite::Error>>(
        &self,
        effect: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        self.sql.with_transaction(effect).await
    }
}

/// Everyone who waits on a key, in one workflow or in all of them.
#[derive(Debug, Clone, PartialEq)]
pub struct EveryoneAt {
    pub channel: WrittenText,
    pub workflow: Option<String>,
}

/// A run as a step of another run sees it. `key` is what it was started with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunSummary {
    pub id: String,
    pub workflow: String,
    pub key: String,
    pub title: String,
    pub status: String,
    pub detail: Option<String>,
    pub tags: Vec<String>,
    pub started_at: String,
    pub ended_at: Option<String>,
}

type Reply<T> = BoxFuture<'static, Result<T, Cause>>;
pub type SendSignal =
    Arc<dyn Fn(SignalAddress, Value, SignalOptions) -> Reply<SignalOutcome> + Send + Sync>;
/// Answers how many waits it woke.
pub type SendSignalToAll = Arc<dyn Fn(EveryoneAt, Value) -> Reply<usize> + Send + Sync>;
/// The payload encoded as its workflow's schema writes it, or why it does not fit. That fails a start
/// only once the engine knows the version and finds no earlier run to answer with under the key.
pub type StartInput = Result<Value, WorkflowInputError>;
pub type StartRun =
    Arc<dyn Fn(String, StartInput, StartOptions) -> Reply<StartResult> + Send + Sync>;
/// Takes the run and the reason.
pub type CancelRun = Arc<dyn Fn(String, String) -> Reply<()> + Send + Sync>;
pub type ListRuns = Arc<dyn Fn(RunFilter) -> Reply<Vec<RunSummary>> + Send + Sync>;

/// Held for as long as a step keeps its pool slot.
pub type PoolTicket = Box<dyn Send + 'static>;

/// What `EngineLink.current` holds once the engine is up.
#[derive(Clone)]
pub struct EngineLinkCurrent {
    pub signal: SendSignal,
    pub signal_all: SendSignalToAll,
    pub start: StartRun,
    pub cancel: CancelRun,
    pub list: ListRuns,
    /// Tell the run that invoked this run, if one did, how it ended.
    pub ended: Arc<dyn Fn(String) -> Reply<()> + Send + Sync>,
    /// Watch the agent turn behind an open wait of a run until it ends: the run, then the wait.
    pub watch_turn: Arc<dyn Fn(String, String) -> Reply<()> + Send + Sync>,
    /// Take a slot from a workflow's named pool: workflow tag, run id, pool name.
    pub pool: Arc<
        dyn Fn(String, String, String) -> BoxFuture<'static, Result<PoolTicket, Cause>>
            + Send
            + Sync,
    >,
}

/// What a step needs of the engine, which exists only once the engine does, while the workflows
/// that use it are registered before. The engine fills this in when it starts.
#[derive(Clone, Default)]
pub struct EngineLink {
    current: Arc<Mutex<Option<EngineLinkCurrent>>>,
    /// The steps of each run that are running in this process right now.
    pub in_flight: InFlight,
}

/// `layerEngineLink`.
pub fn layer_engine_link() -> EngineLink {
    EngineLink::default()
}

impl EngineLink {
    pub fn current(&self) -> Option<EngineLinkCurrent> {
        let current = self.current.lock();
        current.unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn set_current(&self, engine: Option<EngineLinkCurrent>) {
        *self.current.lock().unwrap_or_else(PoisonError::into_inner) = engine;
    }

    /// `engineOf`.
    fn engine(&self) -> Result<EngineLinkCurrent, Cause> {
        self.current()
            .ok_or_else(|| Cause::die("The workflow engine is not up."))
    }
}

struct Running {
    count: usize,
    /// Dropped with the entry, which tells everyone who waits for the run to settle.
    idle: watch::Sender<()>,
}

/// A step cannot be interrupted, so whatever cleans up after a cancelled run waits for it here.
#[derive(Clone, Default)]
pub struct InFlight {
    running: Arc<Mutex<HashMap<String, Running>>>,
}

struct Tracked<'a> {
    in_flight: &'a InFlight,
    run_id: &'a str,
}

impl Drop for Tracked<'_> {
    fn drop(&mut self) {
        self.in_flight.with(|running| {
            if let Some(entry) = running.get_mut(self.run_id) {
                entry.count -= 1;
                if entry.count == 0 {
                    running.remove(self.run_id);
                }
            }
        });
    }
}

impl InFlight {
    fn with<T>(&self, change: impl FnOnce(&mut HashMap<String, Running>) -> T) -> T {
        change(&mut self.running.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Counts `effect` as a step of `run_id` for as long as it runs, however it ends.
    pub async fn track<T>(&self, run_id: &str, effect: impl Future<Output = T>) -> T {
        self.with(|running| {
            let entry = running.entry(run_id.to_owned()).or_insert_with(|| Running {
                count: 0,
                idle: watch::Sender::new(()),
            });
            entry.count += 1;
        });
        let _tracked = Tracked {
            in_flight: self,
            run_id,
        };
        effect.await
    }

    /// Whether a step of `run_id` is running now.
    pub fn busy(&self, run_id: &str) -> bool {
        self.with(|running| running.contains_key(run_id))
    }

    /// Waits until no step of `run_id` is running.
    pub async fn settled(&self, run_id: &str) {
        let idle = self.with(|running| Some(running.get(run_id)?.idle.subscribe()));
        if let Some(mut idle) = idle {
            // Nothing is ever sent, so this ends when the entry is dropped.
            while idle.changed().await.is_ok() {}
        }
    }
}

/// Signals from the step that is running. Its signals are numbered, so a retry sends the same
/// ones.
#[derive(Clone)]
pub struct Signals {
    link: EngineLink,
    owner: String,
    sent: Arc<Mutex<HashMap<String, u64>>>,
}

impl Signals {
    pub async fn send(
        &self,
        address: SignalAddress,
        value: Value,
        id: Option<String>,
        ttl: Option<Value>,
    ) -> Result<SignalOutcome, Cause> {
        let engine = self.link.engine()?;
        let to = match &address {
            SignalAddress::Run { run_id, wait } => ["run", run_id, wait].map(encode_uri_component),
            SignalAddress::Workflow { workflow, channel } => {
                ["key", workflow, &channel.to_string()].map(encode_uri_component)
            }
        }
        .join("/");
        let before = {
            let mut sent = self.sent.lock().unwrap_or_else(PoisonError::into_inner);
            let count = sent.entry(to.clone()).or_default();
            let before = *count;
            *count += 1;
            before
        };
        let id = id.unwrap_or_else(|| format!("{}/signal/{to}/{before}", self.owner));
        (engine.signal)(address, value, SignalOptions { id, ttl }).await
    }

    pub async fn send_all(&self, address: EveryoneAt, value: Value) -> Result<usize, Cause> {
        (self.link.engine()?.signal_all)(address, value).await
    }
}

/// Other runs, from the step that is running: starting, finding and cancelling them.
#[derive(Clone)]
pub struct Runs {
    link: EngineLink,
    run_id: String,
}

impl Runs {
    pub async fn start(
        &self,
        workflow: &str,
        input: StartInput,
        options: StartOptions,
    ) -> Result<StartResult, Cause> {
        (self.link.engine()?.start)(workflow.to_owned(), input, options).await
    }

    pub async fn cancel(&self, target: &str, reason: &str) -> Result<(), Cause> {
        // Cancelling interrupts the run, and this step is the run: it would cut itself off
        // halfway through the cancel.
        if target == self.run_id {
            return Err(Cause::die(
                "A run cannot cancel itself. End it from its body with `stop`.",
            ));
        }
        (self.link.engine()?.cancel)(target.to_owned(), reason.to_owned()).await
    }

    pub async fn list(&self, filter: RunFilter) -> Result<Vec<RunSummary>, Cause> {
        (self.link.engine()?.list)(filter).await
    }
}

/// What the code of one step may use. Its forge keeps what the step touches against it.
#[derive(Clone)]
pub struct InStep {
    pub key_values: KeyValues,
    pub signals: Signals,
    pub runs: Runs,
    pub forge: WorkflowForge,
}

/// The services for the step `name` of `run_id`. Each signal it sends is the two, where it goes,
/// and how many it sent there before, so a retry that sends the same again is not new.
pub fn for_step(
    store: &WorkflowStore,
    key_values: &KeyValues,
    link: &EngineLink,
    forge: &WorkflowForge,
    run_id: &str,
    name: &str,
) -> InStep {
    let references = step_references(Arc::new(store.clone()), run_id.to_owned(), name.to_owned());
    InStep {
        key_values: key_values.clone(),
        signals: Signals {
            link: link.clone(),
            owner: format!("{run_id}/{name}"),
            sent: Arc::default(),
        },
        runs: Runs {
            link: link.clone(),
            run_id: run_id.to_owned(),
        },
        forge: forge.with_step_references(references),
    }
}

/// A value that no longer fits its schema, or never did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreValueError {
    pub key: String,
    pub problem: String,
}

impl fmt::Display for StoreValueError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "The stored value at {} does not fit its schema: {}",
            self.key, self.problem
        )
    }
}

impl std::error::Error for StoreValueError {}

impl From<StoreValueError> for Cause {
    fn from(error: StoreValueError) -> Self {
        Self::Fail(json!({
            "_tag": "StoreValueError",
            "key": error.key,
            "problem": error.problem,
            "message": error.to_string(),
        }))
    }
}
