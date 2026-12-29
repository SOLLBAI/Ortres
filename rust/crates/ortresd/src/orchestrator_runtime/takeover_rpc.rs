//! The two calls by which Node, started with `ORTRES_RUST_ORCHESTRATOR`, leaves the threads to
//! ortresd (apps/server/src/ortresd/OrtresdOrchestration.ts): `takeOver` answers who owns them, and
//! after `begin` ortresd writes.

use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_db::WritableDatabase;
use ortres_protocol::{Failure, Router};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::takeover::{Ownership, Prepared, prepare};
use super::{node_mcp_sessions, node_threads, run};
use crate::owned_tables::now_millis;

const TAKE_OVER: &str = "internal.orchestration.takeOver";
const BEGIN: &str = "internal.orchestration.begin";
const STOP: &str = "internal.orchestration.stop";
const INSTANCES: &str = "internal.orchestration.instances";
const ACCEPT_URL_AUTHENTICATION: &str = "internal.orchestration.acceptUrlAuthentication";

/// What runs the threads needs the ownership for as long as it can write.
pub struct Granted {
    pub ownership: Ownership,
    pub database: WritableDatabase,
    pub database_path: PathBuf,
    pub migration_head: i64,
    /// What `begin` says of Node's server.
    pub server: Value,
}

/// Starts the orchestrator. After an error nobody runs the threads, since
/// something may have been written.
pub type RunThreads = Arc<dyn Fn(Granted) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

static TAKEOVER: LazyLock<Arc<Takeover>> =
    LazyLock::new(|| Arc::new(Takeover::new(Some(run::run_threads()))));

enum State {
    Undecided,
    /// Node runs the threads, and may have started to: this holds until both processes restart.
    Node(String),
    Prepared(Box<Prepared>, PathBuf, i64),
    Ortresd,
}

/// Settled once per run. Node's socket may reconnect, so this belongs to the process.
pub struct Takeover {
    run: Option<RunThreads>,
    state: Mutex<State>,
}

fn invalid(tag: &str) -> Failure {
    Failure::Die(json!(format!("Invalid payload for {tag}")))
}

fn defect(message: impl Into<String>) -> Failure {
    Failure::Die(json!(message.into()))
}

impl Takeover {
    pub fn new(run: Option<RunThreads>) -> Self {
        Self {
            run,
            state: Mutex::new(State::Undecided),
        }
    }

    async fn take_over(&self, payload: &Value) -> Result<Value, Failure> {
        let path = payload["databasePath"].as_str().map(PathBuf::from);
        let path = path.ok_or_else(|| invalid(TAKE_OVER))?;
        let head = payload["migrationHead"].as_i64();
        let head = head.ok_or_else(|| invalid(TAKE_OVER))?;
        let mut state = self.state.lock().await;
        if matches!(*state, State::Undecided) {
            *state = self.decide(path, head).await?;
        }
        match &*state {
            State::Node(reason) => Ok(json!({ "owner": "node", "reason": reason })),
            State::Prepared(prepared, ..) => Ok(json!({
                "owner": "ortresd",
                "backup": prepared.backup().to_string_lossy(),
            })),
            State::Undecided | State::Ortresd => Err(defect("ortresd already runs the threads")),
        }
    }

    async fn decide(&self, path: PathBuf, head: i64) -> Result<State, Failure> {
        if self.run.is_none() {
            let reason = "this version of ortresd cannot run threads yet";
            return Ok(State::Node(reason.to_owned()));
        }
        let database_path = path.clone();
        let prepared = tokio::task::spawn_blocking(move || prepare(&path, head, now_millis()))
            .await
            .map_err(|error| defect(error.to_string()))?;
        Ok(match prepared {
            Ok(prepared) => State::Prepared(Box::new(prepared), database_path, head),
            Err(refusal) => {
                tracing::warn!(%refusal, "ortresd leaves the threads to Node");
                State::Node(refusal.to_string())
            }
        })
    }

    async fn begin(&self, server: Value) -> Result<Value, Failure> {
        let mut state = self.state.lock().await;
        let Some(run) = &self.run else {
            return Err(defect("ortresd does not run the threads"));
        };
        // Settled before the first write, so that no failure or lost caller can lead to a second.
        let previous = std::mem::replace(&mut *state, State::Ortresd);
        let (prepared, database_path, migration_head) = match previous {
            State::Prepared(prepared, path, head) => (prepared, path, head),
            other => {
                *state = other;
                return Err(defect(
                    "ortresd was not asked to run the threads, or already does",
                ));
            }
        };
        let (ownership, database) = prepared.begin();
        let started = run(Granted {
            ownership,
            database,
            database_path,
            migration_head,
            server,
        });
        // Its own task: a start that was given up halfway could leave agents running.
        tokio::spawn(started)
            .await
            .map_err(|error| defect(error.to_string()))?
            .map(|()| Value::Null)
            .map_err(defect)
    }
}

pub fn routes(router: Router) -> Router {
    node_mcp_sessions::routes(node_threads::routes(routes_of(router, &TAKEOVER)))
}

fn routes_of(router: Router, takeover: &Arc<Takeover>) -> Router {
    let (asked, confirmed) = (Arc::clone(takeover), Arc::clone(takeover));
    router
        .unary(TAKE_OVER, move |payload, _| {
            let takeover = Arc::clone(&asked);
            async move { takeover.take_over(&payload).await }.boxed()
        })
        .unary(BEGIN, move |payload, _| {
            let takeover = Arc::clone(&confirmed);
            async move { takeover.begin(payload).await }.boxed()
        })
        .unary(STOP, |_, _| {
            async {
                crate::workflows::host::WORKFLOWS.close().await;
                run::stop().await;
                Ok(Value::Null)
            }
            .boxed()
        })
        .unary(INSTANCES, |payload, _| {
            let received = run::INSTANCES.receive(payload);
            std::future::ready(
                received
                    .map(|()| Value::Null)
                    .ok_or_else(|| invalid(INSTANCES)),
            )
            .boxed()
        })
        .unary(ACCEPT_URL_AUTHENTICATION, |payload, _| {
            async move {
                let threads = run::running().map_err(defect)?;
                let accepted = threads.agents.accept_url_authentication(&payload).await;
                Ok(json!(accepted))
            }
            .boxed()
        })
}

#[cfg(test)]
#[path = "takeover_rpc_tests.rs"]
mod tests;
