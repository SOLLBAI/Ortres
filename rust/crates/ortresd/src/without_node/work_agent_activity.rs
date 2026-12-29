//! Publishes what the agents do to Ortres Connect, for the phones that follow it, while the user's
//! setting for that is on (`apps/server/src/relay/AgentAwarenessRelay.ts`).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use futures::StreamExt as _;
use futures::stream::BoxStream;

use crate::auth::owner;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::cloud::environment_keys;
use crate::fetch_client::fetch_client;
use crate::forge::source_control_github::server_git_hub_rest::HttpClient;
use crate::orchestrator_runtime::run;
use crate::owned_tables::now_millis;
use crate::relay::agent_awareness_relay::{
    AgentAwarenessRelay, AgentAwarenessRelayOptions, AgentAwarenessRelayProjects,
    AgentAwarenessRelayThreads, RelayClock,
};
use crate::watch_directory_replacements::AbortOnDrop;

struct Clock;

impl RelayClock for Clock {
    fn now_ms(&self) -> i64 {
        now_millis()
    }

    fn set_timeout(&self, delay_ms: u64, callback: Box<dyn FnOnce() + Send>) -> Box<dyn Send> {
        Box::new(AbortOnDrop(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            callback();
        })))
    }
}

struct Sources {
    secrets: Arc<ServerSecretStore>,
    environment_id: String,
    threads: Arc<dyn AgentAwarenessRelayThreads>,
    projects: Arc<dyn AgentAwarenessRelayProjects>,
    http: HttpClient,
    started_at: i64,
}

/// Call it once sign-in is open, with the time from before the threads started. `None` without
/// Ortres Connect or without threads.
pub async fn start(secrets_dir: &Path, started_at: i64) -> anyhow::Result<Option<AbortOnDrop>> {
    let (Some(connect), Ok(running)) = (owner::connect(), run::running()) else {
        return Ok(None);
    };
    let parts = crate::server_get_config::parts().await;
    let parts = parts.context("the server does not know itself")?;
    let own = parts.environment().await.context("no environment")?;
    let id = own["environmentId"].as_str();
    let sources = Sources {
        secrets: Arc::new(ServerSecretStore::open(secrets_dir)?),
        environment_id: id.context("the environment has no id")?.to_owned(),
        threads: Arc::clone(&running.runtime.threads) as _,
        projects: Arc::clone(&running.projects) as _,
        http: fetch_client(),
        started_at,
    };
    let publishing = publish(relay(sources)?, connect.catch_ups());
    Ok(Some(AbortOnDrop(tokio::spawn(publishing))))
}

fn relay(sources: Sources) -> anyhow::Result<AgentAwarenessRelay> {
    let signing_key = environment_keys::layer(sources.secrets.as_ref())?;
    Ok(AgentAwarenessRelay::new(AgentAwarenessRelayOptions {
        secrets: sources.secrets,
        environment_id: sources.environment_id,
        threads: sources.threads,
        projects: sources.projects,
        random_uuid_v4: Box::new(|| uuid::Uuid::new_v4().to_string()),
        signing_key: Arc::new(signing_key),
        fetch: Arc::new(sources.http),
        clock: Arc::new(Clock),
        started_at: sources.started_at,
    }))
}

/// Dropping it stops the relay too.
async fn publish(relay: AgentAwarenessRelay, mut catch_ups: BoxStream<'static, ()>) {
    relay.start(None).await;
    while catch_ups.next().await.is_some() {
        relay.request_catch_up();
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "work_agent_activity_tests.rs"]
mod tests;
