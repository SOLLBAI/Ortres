//! The two calls by which Node, started with `ORTRES_RUST_ORCHESTRATOR`, leaves the threads to
//! ortresd (apps/server/src/ortresd/OrtresdOrchestration.ts): `takeOver` answers who owns them, and
//! after `begin` ortresd writes.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_db::WritableDatabase;
use ortres_protocol::{Failure, Router};
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use ortres_provider::server_mcp_provider_sessions::McpProviderSessions;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::takeover::{Ownership, Prepared, Refusal, prepare};
use super::{node_mcp_sessions, node_threads, run};
use crate::acp_registry_host::MakeSessionRuntimes;
use crate::owned_tables::now_millis;
use crate::provider::provider_auth_service::ProviderAuthService;

const TAKE_OVER: &str = "internal.orchestration.takeOver";
const BEGIN: &str = "internal.orchestration.begin";
const STOP: &str = "internal.orchestration.stop";
const INSTANCES: &str = "internal.orchestration.instances";
const ACCEPT_URL_AUTHENTICATION: &str = "internal.orchestration.acceptUrlAuthentication";

/// For an ortresd that this one replaces to stop.
const ALONE_WAIT: Duration = Duration::from_secs(10);

/// What the threads share with the providers of this process, when Node has none.
pub struct Alone {
    pub mcp_sessions: McpProviderSessions,
    pub continuation_requests: ProviderContinuationRequests,
    pub auth: ProviderAuthService,
    pub session_runtimes: MakeSessionRuntimes,
}

/// What runs the threads needs the ownership for as long as it can write.
pub struct Granted {
    pub ownership: Ownership,
    pub database: WritableDatabase,
    pub database_path: PathBuf,
    pub migration_head: i64,
    /// What `begin` says of Node's server.
    pub server: Value,
    /// `None` when Node has the providers.
    pub alone: Option<Alone>,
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

async fn prepare_alone(database_path: &Path, migration_head: i64) -> Result<Prepared, String> {
    let deadline = Instant::now() + ALONE_WAIT;
    loop {
        let path = database_path.to_owned();
        // Each attempt waits for the lock itself.
        let prepared =
            tokio::task::spawn_blocking(move || prepare(&path, migration_head, now_millis()))
                .await
                .map_err(|error| error.to_string())?;
        match prepared {
            Err(Refusal::Owned) if Instant::now() < deadline => {}
            prepared => return prepared.map_err(|refusal| refusal.to_string()),
        }
    }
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
        let begun = self.start_writing(server, None).await;
        begun.map(|()| Value::Null).map_err(defect)
    }

    /// Without Node. After an error nobody runs the threads for the rest of the run.
    async fn own_alone(
        &self,
        database_path: &Path,
        migration_head: i64,
        server: Value,
        alone: Alone,
    ) -> Result<(), String> {
        {
            let mut state = self.state.lock().await;
            if !matches!(*state, State::Undecided) {
                return Err("who runs the threads is already settled".to_owned());
            }
            let prepared = prepare_alone(database_path, migration_head).await?;
            let path = database_path.to_owned();
            *state = State::Prepared(Box::new(prepared), path, migration_head);
        }
        self.start_writing(server, Some(alone)).await
    }

    async fn start_writing(&self, server: Value, alone: Option<Alone>) -> Result<(), String> {
        let mut state = self.state.lock().await;
        let run = (self.run.as_ref()).ok_or("ortresd does not run the threads")?;
        // Settled before the first write, so that no failure or lost caller can lead to a second.
        let previous = std::mem::replace(&mut *state, State::Ortresd);
        let (prepared, database_path, migration_head) = match previous {
            State::Prepared(prepared, path, head) => (prepared, path, head),
            other => {
                *state = other;
                return Err("ortresd was not asked to run the threads, or already does".to_owned());
            }
        };
        let (ownership, database) = prepared.begin();
        let started = run(Granted {
            ownership,
            database,
            database_path,
            migration_head,
            server,
            alone,
        });
        // Its own task: a start that was given up halfway could leave agents running.
        tokio::spawn(started)
            .await
            .map_err(|error| error.to_string())?
    }
}

/// Runs the threads of a server that no Node runs, over [`run::INSTANCES`], which has to be filled.
pub async fn own_alone(
    database_path: &Path,
    migration_head: i64,
    server: Value,
    alone: Alone,
) -> Result<(), String> {
    let taken = TAKEOVER.own_alone(database_path, migration_head, server, alone);
    taken.await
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
