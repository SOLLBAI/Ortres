//! What `ClusterWorkflowEngine` does for `WorkflowEngine.ts`: runs the body of each run from its
//! start each time the run goes on, and is the [`WorkflowInstance`] those passes go by.
//!
//! A run has one driver at most. A run with something failed does nothing more until it is resumed.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};
use tokio::task::AbortHandle;

use super::Core;
use super::journal::{ACTIVITY, CLOCK, DEFERRED, DONE, Entries, FAILED, RUN};
use crate::payload_signer::{base64url_decode, base64url_encode};
use crate::workflows::workflow::ask_kinds::{EnginePayload, engine_tag};
use crate::workflows::workflow::{Cause, WorkflowInstance, text};

/// How long a clock waits before it looks at the time again: a sleeping machine stops timers.
const CLOCK_LOOK_AGAIN: Duration = Duration::from_secs(60);

/// What an activity under way ends with: nothing until then, and nothing inside when it failed.
type Ending = Option<Result<Value, ()>>;

#[derive(Default)]
struct Memory {
    entries: Entries,
    running: HashMap<String, watch::Receiver<Ending>>,
    clocks: std::collections::HashSet<String>,
}

impl Memory {
    fn get(&self, kind: &str, name: &str) -> Option<&Value> {
        self.entries.get(&(kind.to_owned(), name.to_owned()))
    }

    fn put(&mut self, kind: &str, name: &str, value: Value) {
        let at = (kind.to_owned(), name.to_owned());
        self.entries.entry(at).or_insert(value);
    }

    fn failure(&self) -> Option<String> {
        let failed = self.entries.iter().find(|((kind, _), _)| kind == FAILED);
        failed.map(|(_, cause)| cause.as_str().unwrap_or_default().to_owned())
    }
}

type Shared = Arc<Mutex<Memory>>;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Live {
    memory: Option<Shared>,
    /// Counts what happened to the run, so a pass that waits sees it came meanwhile.
    happened: u64,
    driver: Option<AbortHandle>,
}

/// The runs this engine has in hand.
#[derive(Default)]
pub(super) struct Runs {
    live: Mutex<HashMap<String, Live>>,
}

impl Runs {
    fn with<T>(&self, run_id: &str, change: impl FnOnce(&mut Live) -> T) -> T {
        change(lock(&self.live).entry(run_id.to_owned()).or_default())
    }
}

/// `engine.poll`.
pub(super) enum Poll {
    /// Under way, or never executed here.
    Pending,
    /// With the cause when it is a failure that holds it.
    Suspended(Option<String>),
    Complete,
}

async fn memory_of(core: &Core, run_id: &str) -> rusqlite::Result<Shared> {
    if let Some(memory) = core.runs.with(run_id, |live| live.memory.clone()) {
        return Ok(memory);
    }
    let entries = core.journal.load(run_id).await?;
    Ok(core.runs.with(run_id, |live| {
        Arc::clone(live.memory.get_or_insert_with(|| {
            Arc::new(Mutex::new(Memory {
                entries,
                ..Memory::default()
            }))
        }))
    }))
}

/// Writes it down, then holds it.
async fn keep(
    core: &Core,
    memory: &Shared,
    run_id: &str,
    kind: &str,
    name: &str,
    value: Value,
) -> rusqlite::Result<()> {
    core.journal.keep(run_id, kind, name, &value).await?;
    lock(memory).put(kind, name, value);
    Ok(())
}

/// Something happened to the run: its body goes over again, or goes on doing so.
pub(super) fn kick(core: &Arc<Core>, run_id: &str) {
    let mut live = lock(&core.runs.live);
    let entry = live.entry(run_id.to_owned()).or_default();
    entry.happened += 1;
    if entry.driver.is_some() {
        return;
    }
    let (weak, run_id) = (Arc::downgrade(core), run_id.to_owned());
    entry.driver = core.scope.fork(async move {
        if let Some(core) = weak.upgrade() {
            drive(core, run_id).await;
        }
    });
}

async fn drive(core: Arc<Core>, run_id: String) {
    loop {
        let seen = core.runs.with(&run_id, |live| live.happened);
        let waiting = pass(&core, &run_id).await;
        let again = core.runs.with(&run_id, |live| {
            let again = waiting && live.happened != seen;
            if !again {
                live.driver = None;
            }
            again
        });
        if !again {
            return;
        }
    }
}

/// One pass over the body. True when it stopped to wait, so what happened meanwhile counts.
async fn pass(core: &Arc<Core>, run_id: &str) -> bool {
    let memory = match memory_of(core, run_id).await {
        Ok(memory) => memory,
        Err(error) => {
            tracing::warn!(%error, run_id, "Could not read a workflow run's journal");
            return false;
        }
    };
    let (done, held, payload) = {
        let memory = lock(&memory);
        (
            memory.get(DONE, "").is_some(),
            memory.failure().is_some(),
            memory.get(RUN, "").cloned(),
        )
    };
    let Some(payload) = payload.filter(|_| !done && !held) else {
        return false;
    };
    let tag = payload["engineTag"].as_str().unwrap_or_default();
    let Some(handler) = core.handlers.get(tag) else {
        return false;
    };
    let Ok(payload) = serde_json::from_value::<EnginePayload>(payload.clone()) else {
        return false;
    };
    let suspended = Arc::new(Notify::new());
    let instance = Arc::new(Instance {
        core: Arc::clone(core),
        tag: tag.to_owned(),
        run_id: run_id.to_owned(),
        memory: Arc::clone(&memory),
        suspended: Arc::clone(&suspended),
    });
    let body = AssertUnwindSafe(async { handler(payload, run_id.to_owned(), instance).await });
    let ended = tokio::select! {
        biased;
        ended = body.catch_unwind() => ended,
        () = suspended.notified() => return true,
    };
    let kept = match ended {
        Ok(Ok(outcome)) => {
            let outcome = serde_json::to_value(outcome).unwrap_or_default();
            keep(core, &memory, run_id, DONE, "", outcome).await
        }
        // The layer paused the run and said why.
        Ok(Err(cause)) => keep(core, &memory, run_id, FAILED, "", json!(text(&cause))).await,
        // A defect the layer did not live to see.
        Err(_) => {
            let cause = "The workflow broke.";
            let paused = core.store.run_paused(run_id, cause, None).await;
            paused.and(keep(core, &memory, run_id, FAILED, "", json!(cause)).await)
        }
    };
    if let Err(error) = kept {
        tracing::warn!(%error, run_id, "Could not keep how a workflow run ended");
    }
    false
}

/// `engine.execute` with `discard`: one the engine has is left as it is.
pub(super) async fn execute(
    core: &Arc<Core>,
    name: &str,
    version: f64,
    run_id: &str,
    key: &str,
    input: &Value,
) -> rusqlite::Result<()> {
    let memory = memory_of(core, run_id).await?;
    let known = lock(&memory).get(RUN, "").is_some();
    if !known {
        // Another engine ran it: from the start here, its finished steps would happen again.
        if !core.store.steps(run_id).await?.is_empty() {
            return Ok(());
        }
        let payload = json!({
            "engineTag": engine_tag(name, version),
            "idempotencyKey": key,
            "input": input,
        });
        keep(core, &memory, run_id, RUN, "", payload).await?;
    }
    kick(core, run_id);
    Ok(())
}

/// `engine.poll`.
pub(super) async fn poll(core: &Core, run_id: &str) -> rusqlite::Result<Poll> {
    let memory = memory_of(core, run_id).await?;
    let driven = core.runs.with(run_id, |live| live.driver.is_some());
    let memory = lock(&memory);
    Ok(if memory.get(DONE, "").is_some() {
        Poll::Complete
    } else if let Some(cause) = memory.failure() {
        Poll::Suspended(Some(cause))
    } else if driven || memory.get(RUN, "").is_none() {
        Poll::Pending
    } else {
        Poll::Suspended(None)
    })
}

/// `engine.resume`: what failed runs again.
pub(super) async fn resume(core: &Arc<Core>, run_id: &str) -> rusqlite::Result<()> {
    if let Poll::Suspended(_) = poll(core, run_id).await? {
        let memory = memory_of(core, run_id).await?;
        core.journal.forget(run_id, FAILED).await?;
        lock(&memory).entries.retain(|(kind, _), _| kind != FAILED);
        kick(core, run_id);
    }
    Ok(())
}

/// `engine.interrupt`: the body is dropped for good. Activities under way go on.
pub(super) async fn interrupt(core: &Core, run_id: &str) -> rusqlite::Result<()> {
    let memory = memory_of(core, run_id).await?;
    keep(core, &memory, run_id, DONE, "", json!("interrupted")).await?;
    let driver = core.runs.with(run_id, |live| live.driver.take());
    if let Some(driver) = driver {
        driver.abort();
    }
    Ok(())
}

/// `clearAddress` of the run's workflow and clocks.
pub(super) async fn clear(core: &Core, run_id: &str) -> rusqlite::Result<()> {
    core.journal.clear(run_id).await?;
    lock(&core.runs.live).remove(run_id);
    Ok(())
}

/// `DurableDeferred.TokenParsed`: the workflow, the run and the deferred.
fn token_of(tag: &str, run_id: &str, deferred: &str) -> String {
    base64url_encode(json!([tag, run_id, deferred]).to_string().as_bytes())
}

fn parsed(token: &str) -> Option<(String, String, String)> {
    serde_json::from_slice(&base64url_decode(token)?).ok()
}

/// `DurableDeferred.succeed` by its token. The first value stays.
pub(super) async fn succeed(core: &Arc<Core>, token: &str, value: Value) -> rusqlite::Result<()> {
    let Some((_, run_id, deferred)) = parsed(token) else {
        tracing::warn!("A wait of a workflow run is not one of this engine's");
        return Ok(());
    };
    let memory = memory_of(core, &run_id).await?;
    keep(core, &memory, &run_id, DEFERRED, &deferred, value).await?;
    kick(core, &run_id);
    Ok(())
}

struct Instance {
    core: Arc<Core>,
    tag: String,
    run_id: String,
    memory: Shared,
    suspended: Arc<Notify>,
}

/// The pass stops here: the future never resolves, and the body is dropped.
fn suspend<T: Send + 'static>(suspended: &Notify) -> BoxFuture<'static, T> {
    suspended.notify_one();
    std::future::pending().boxed()
}

/// One try of one activity, to its end, whether or not a body still waits for it.
async fn run_activity(
    core: Arc<Core>,
    memory: Shared,
    run_id: String,
    name: String,
    execute: BoxFuture<'static, Result<Value, Cause>>,
    ending: watch::Sender<Ending>,
) {
    let done = AssertUnwindSafe(execute).catch_unwind().await;
    let done = match done {
        Ok(done) => done,
        Err(_) => Err(Cause::die("The step broke.")),
    };
    let done = match done {
        Ok(value) => keep(&core, &memory, &run_id, ACTIVITY, &name, value.clone())
            .await
            .map(|()| value)
            .map_err(Cause::from),
        Err(cause) => Err(cause),
    };
    let done = match done {
        Ok(value) => Ok(value),
        Err(cause) => {
            let why = json!(text(&cause));
            if let Err(error) = keep(&core, &memory, &run_id, FAILED, &name, why.clone()).await {
                tracing::warn!(%error, run_id, "Could not keep that a workflow step failed");
                lock(&memory).put(FAILED, &name, why);
            }
            Err(())
        }
    };
    lock(&memory).running.remove(&name);
    ending.send_replace(Some(done));
    kick(&core, &run_id);
}

impl WorkflowInstance for Instance {
    fn activity(
        &self,
        name: &str,
        execute: BoxFuture<'static, Result<Value, Cause>>,
    ) -> BoxFuture<'static, Value> {
        let mut ended = {
            let mut memory = lock(&self.memory);
            if let Some(stored) = memory.get(ACTIVITY, name) {
                return std::future::ready(stored.clone()).boxed();
            }
            if memory.get(FAILED, name).is_some() {
                return suspend(&self.suspended);
            }
            match memory.running.get(name) {
                Some(ended) => ended.clone(),
                None => {
                    let (ending, ended) = watch::channel(None);
                    memory.running.insert(name.to_owned(), ended.clone());
                    // In a closed scope it never starts, and whoever waits is being ended too.
                    self.core.activities.fork(run_activity(
                        Arc::clone(&self.core),
                        Arc::clone(&self.memory),
                        self.run_id.clone(),
                        name.to_owned(),
                        execute,
                        ending,
                    ));
                    ended
                }
            }
        };
        let suspended = Arc::clone(&self.suspended);
        async move {
            // Copied out: the channel's guard must not be held across the suspension.
            let done = (ended.wait_for(Option::is_some).await)
                .ok()
                .and_then(|done| done.clone());
            match done {
                Some(Ok(value)) => value,
                _ => suspend(&suspended).await,
            }
        }
        .boxed()
    }

    fn deferred_token(&self, deferred: &str) -> String {
        token_of(&self.tag, &self.run_id, deferred)
    }

    fn deferred_await(&self, deferred: &str) -> BoxFuture<'static, Value> {
        match lock(&self.memory).get(DEFERRED, deferred) {
            Some(value) => std::future::ready(value.clone()).boxed(),
            None => suspend(&self.suspended),
        }
    }

    fn deferred_succeed(&self, token: &str, value: Value) -> BoxFuture<'static, Result<(), Cause>> {
        let (core, token) = (Arc::clone(&self.core), token.to_owned());
        async move { Ok(succeed(&core, &token, value).await?) }.boxed()
    }

    fn clock_sleep(&self, name: &str, duration: Duration) -> BoxFuture<'static, ()> {
        let now = (self.core.clock)();
        let length = i64::try_from(duration.as_millis()).unwrap_or(i64::MAX);
        let (wakes, unarmed) = {
            let mut memory = lock(&self.memory);
            let kept = memory.get(CLOCK, name).and_then(Value::as_i64);
            let wakes = kept.unwrap_or_else(|| now.saturating_add(length));
            memory.put(CLOCK, name, json!(wakes));
            (wakes, now < wakes && memory.clocks.insert(name.to_owned()))
        };
        // Written and timed apart from the body, which may be dropped before either is done.
        let (core, run_id, name) = (Arc::clone(&self.core), self.run_id.clone(), name.to_owned());
        let write = {
            let (core, run_id) = (Arc::clone(&core), run_id.clone());
            async move {
                let kept = core
                    .journal
                    .keep(&run_id, CLOCK, &name, &json!(wakes))
                    .await;
                if let Err(error) = kept {
                    tracing::warn!(%error, run_id, "Could not keep when a workflow run wakes");
                }
            }
        };
        if unarmed {
            self.core.scope.fork(async move {
                write.await;
                loop {
                    let left = wakes.saturating_sub((core.clock)());
                    let Ok(left) = u64::try_from(left) else {
                        break;
                    };
                    if left == 0 {
                        break;
                    }
                    (core.sleep)(Duration::from_millis(left).min(CLOCK_LOOK_AGAIN)).await;
                }
                kick(&core, &run_id);
            });
        }
        if now >= wakes {
            return std::future::ready(()).boxed();
        }
        suspend(&self.suspended)
    }
}

/// Whether this engine never executed the run.
pub(super) async fn is_stray(core: &Core, run_id: &str) -> rusqlite::Result<bool> {
    let memory = memory_of(core, run_id).await?;
    let known = lock(&memory).get(RUN, "").is_some();
    Ok(!known)
}
