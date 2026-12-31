//! Takes the ownership of the threads, once per run of this process.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use ortres_db::WritableDatabase;
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use ortres_provider::server_mcp_provider_sessions::McpProviderSessions;
use serde_json::Value;
use tokio::sync::Mutex;

use super::run;
use super::takeover::{Ownership, Prepared, Refusal, prepare};
use crate::acp_registry_host::MakeSessionRuntimes;
use crate::owned_tables::now_millis;
use crate::provider::provider_auth_service::ProviderAuthService;

/// For an ortresd that this one replaces to stop.
const ALONE_WAIT: Duration = Duration::from_secs(10);

/// What the threads share with the providers of this process.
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
    /// What the orchestrator is told of this server.
    pub server: Value,
    pub alone: Option<Alone>,
}

/// Starts the orchestrator. After an error nobody runs the threads, since
/// something may have been written.
pub type RunThreads = Arc<dyn Fn(Granted) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

static TAKEOVER: LazyLock<Arc<Takeover>> =
    LazyLock::new(|| Arc::new(Takeover::new(Some(run::run_threads()))));

enum State {
    Undecided,
    Prepared(Box<Prepared>, PathBuf, i64),
    Ortresd,
}

/// Settled once per run.
pub struct Takeover {
    run: Option<RunThreads>,
    state: Mutex<State>,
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

    /// After an error nobody runs the threads for the rest of the run.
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

/// Runs the threads of this server, over [`run::INSTANCES`], which has to be filled.
pub async fn own_alone(
    database_path: &Path,
    migration_head: i64,
    server: Value,
    alone: Alone,
) -> Result<(), String> {
    let taken = TAKEOVER.own_alone(database_path, migration_head, server, alone);
    taken.await
}

#[cfg(test)]
#[path = "takeover_rpc_tests.rs"]
mod tests;
