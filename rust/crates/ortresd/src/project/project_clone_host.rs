//! Whose the project clones of this run are, and what Node's `ProjectCloneTracker` asks of them
//! (`layerTracker` in apps/server/src/ortresd/OrtresdProjectClones.ts).

use std::sync::{Arc, OnceLock};

use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _, stream};
use ortres_protocol::{Failure, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::methods::hand_back;
use crate::project::project_clone_rpc::{encode, started, subscribe};
use crate::project::project_clone_tracker::{PreparedProjectClone, ProjectCloneStartInput};
use crate::source_control::source_control_rpc::{SourceControlState, repository_failure};

const START: &str = "internal.projectClones.start";
const CANCEL: &str = "internal.projectClones.cancel";
const RETRY: &str = "internal.projectClones.retry";
const DISCARD: &str = "internal.projectClones.discard";
const GET: &str = "internal.projectClones.get";
const SUBSCRIBE: &str = "internal.projectClones.subscribe";

pub struct ProjectClones {
    /// `None` inside: ortresd has no clones in this run, and Node's own tracker has them all.
    settled: OnceLock<Option<Arc<SourceControlState>>>,
}

pub static PROJECT_CLONES: ProjectClones = ProjectClones::new();

type Answer = BoxFuture<'static, Result<Value, Failure>>;

impl ProjectClones {
    pub const fn new() -> Self {
        Self {
            settled: OnceLock::new(),
        }
    }

    /// Once a run and before the first client, so that no clone starts while it is open whose it
    /// would be.
    pub fn settle(&self, clones: Option<Arc<SourceControlState>>) {
        let _ = self.settled.set(clones);
    }

    /// The clones here, `None` before `settle`, when no clone of this run exists yet.
    fn here(&self) -> Result<Option<Arc<SourceControlState>>, Failure> {
        match self.settled.get() {
            None => Ok(None),
            Some(None) => Err(hand_back()),
            Some(Some(clones)) => Ok(Some(Arc::clone(clones))),
        }
    }

    /// The clone of a project held here; `None` when Node's tracker has them.
    pub fn snapshot(
        &self,
        project_id: &str,
    ) -> Option<Option<super::project_clone_tracker::ProjectCloneSnapshot>> {
        match self.settled.get() {
            None => Some(None),
            Some(None) => ortres_fs::collation::alone().then_some(None),
            Some(Some(clones)) => Some(clones.clones.get(project_id)),
        }
    }

    /// The source control of this process, `None` when Node has it.
    pub fn source_control(&self) -> Option<Arc<SourceControlState>> {
        self.settled.get()?.clone()
    }

    /// Whether a deleted project's clone can be stopped here.
    pub fn are_here(&self) -> bool {
        !matches!(self.settled.get(), Some(None))
    }

    /// Without Node nobody else has clones, so there is none to stop when there are none here.
    pub fn may_delete(&self, is_alone: bool) -> bool {
        is_alone || self.are_here()
    }

    /// Ends the clone of a deleted project and removes what it wrote. Ask [`Self::are_here`] first.
    pub async fn discard(&self, project_id: &str) {
        if let Some(Some(clones)) = self.settled.get() {
            clones.clones.discard(project_id).await;
        }
    }

    fn serving(&self) -> Result<Arc<SourceControlState>, Failure> {
        self.here()?
            .ok_or_else(|| Failure::Die(json!("ortresd does not serve project clones yet")))
    }

    /// Stops every running clone and waits for its git, which removes what it wrote. It must run
    /// on every way out of ortresd: the next run knows nothing of these clones.
    pub async fn close(&self) {
        if let Some(Some(clones)) = self.settled.get() {
            clones.clones.close().await;
        }
    }
}

/// Node must not take an invalid request for a hand-back, or its own tracker would answer.
fn invalid(tag: &str) -> Failure {
    Failure::Die(json!(format!("Invalid payload for {tag}")))
}

fn project_id(tag: &str, payload: &Value) -> Result<String, Failure> {
    let id = payload["projectId"].as_str().filter(|id| !id.is_empty());
    id.map(str::to_owned).ok_or_else(|| invalid(tag))
}

/// A clone whose repository Node looked up, for settings only Node can read. `cloneUrl` may carry
/// credentials.
#[derive(Deserialize)]
struct PreparedStart {
    input: ProjectCloneStartInput,
    prepared: PreparedProjectClone,
}

// One boxed future for each method: see `Answer` in project_clone_rpc.rs.
fn start(clones: Arc<SourceControlState>, payload: Value) -> Answer {
    Box::pin(async move {
        // The error would quote the payload.
        let PreparedStart { input, prepared } =
            serde_json::from_value(payload).map_err(|_| invalid(START))?;
        let hooks = Arc::new(clones.clone_hooks.clone());
        started((clones.clones.start_prepared(input, prepared, hooks)).await)
    })
}

fn cancel(clones: Arc<SourceControlState>, payload: Value) -> Answer {
    Box::pin(async move {
        let id = project_id(CANCEL, &payload)?;
        Ok(json!(clones.clones.cancel(&id).await))
    })
}

fn retry(clones: Arc<SourceControlState>, payload: Value) -> Answer {
    Box::pin(async move {
        let id = project_id(RETRY, &payload)?;
        let retried = clones.clones.retry(&id).await;
        retried
            .map(|applied| json!(applied))
            .map_err(repository_failure)
    })
}

fn discard(clones: Option<Arc<SourceControlState>>, payload: Value) -> Answer {
    Box::pin(async move {
        let id = project_id(DISCARD, &payload)?;
        if let Some(clones) = clones {
            clones.clones.discard(&id).await;
        }
        Ok(Value::Null)
    })
}

fn get(clones: Option<Arc<SourceControlState>>, payload: Value) -> Answer {
    Box::pin(async move {
        let id = project_id(GET, &payload)?;
        encode(&clones.and_then(|clones| clones.clones.get(&id)))
    })
}

fn answer(
    clones: Result<Arc<SourceControlState>, Failure>,
    payload: Value,
    run: fn(Arc<SourceControlState>, Value) -> Answer,
) -> Answer {
    match clones {
        Ok(clones) => run(clones, payload),
        Err(failure) => std::future::ready(Err(failure)).boxed(),
    }
}

pub fn routes(router: Router, clones: &'static ProjectClones) -> Router {
    router
        .unary(START, |payload, _| answer(clones.serving(), payload, start))
        .unary(CANCEL, |payload, _| {
            answer(clones.serving(), payload, cancel)
        })
        .unary(RETRY, |payload, _| answer(clones.serving(), payload, retry))
        .unary(DISCARD, |payload, _| match clones.here() {
            Ok(clones) => discard(clones, payload),
            Err(failure) => std::future::ready(Err(failure)).boxed(),
        })
        .unary(GET, |payload, _| match clones.here() {
            Ok(clones) => get(clones, payload),
            Err(failure) => std::future::ready(Err(failure)).boxed(),
        })
        .stream(SUBSCRIBE, |_, _| match clones.serving() {
            Ok(clones) => subscribe(&clones.clones),
            Err(failure) => stream::once(async { Err(failure) }).boxed(),
        })
}

#[cfg(test)]
#[path = "project_clone_host_tests.rs"]
pub(crate) mod tests;
