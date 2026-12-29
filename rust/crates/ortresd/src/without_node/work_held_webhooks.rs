//! Asks the relay for the webhooks that it held while this server was away, each time the tunnel
//! connects (`apps/server/src/relay/HeldHooksWaker.ts`).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use futures::StreamExt as _;
use futures::stream::BoxStream;
use ortres_shared::agent_awareness::encode_uri_component;
use reqwest::Method;

use crate::auth::owner;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::cloud::config::HOLD_WEBHOOKS_WHILE_OFFLINE_SECRET;
use crate::cloud::link_state::LinkState;
use crate::cloud::relay_response::{RelayCall, call_relay};
use crate::fetch_client::fetch_client;
use crate::forge::source_control_github::server_git_hub_rest::HttpClient;
use crate::owned_tables::now_millis;
use crate::watch_directory_replacements::AbortOnDrop;

/// cloudflared registers several connections each time it connects.
const QUIET: Duration = Duration::from_secs(3);
const TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_WAITS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

struct HeldWebhooks {
    secrets: Arc<ServerSecretStore>,
    environment_id: String,
    http: HttpClient,
}

/// Call it once sign-in is open. `None` without Ortres Connect.
pub async fn start(secrets_dir: &Path) -> anyhow::Result<Option<AbortOnDrop>> {
    let Some(connect) = owner::connect() else {
        return Ok(None);
    };
    let parts = crate::server_get_config::parts().await;
    let parts = parts.context("the server does not know itself")?;
    let own = parts.environment().await.context("no environment")?;
    let id = own["environmentId"].as_str();
    let held = HeldWebhooks {
        secrets: Arc::new(ServerSecretStore::open(secrets_dir)?),
        environment_id: id.context("the environment has no id")?.to_owned(),
        http: fetch_client(),
    };
    let following = async move { held.follow(connect.tunnel_connected()).await };
    Ok(Some(AbortOnDrop(tokio::spawn(following))))
}

impl HeldWebhooks {
    async fn follow(&self, mut connected: BoxStream<'static, ()>) {
        while connected.next().await.is_some() {
            while let Ok(Some(())) = tokio::time::timeout(QUIET, connected.next()).await {}
            match self.wake_with_retries().await {
                Ok(true) => {
                    tracing::info!("Ortres Connect is delivering held webhook requests");
                }
                Ok(false) => {}
                Err(error) => tracing::warn!(
                    error,
                    "Could not ask Ortres Connect to deliver held webhook requests"
                ),
            }
        }
    }

    async fn wake_with_retries(&self) -> Result<bool, String> {
        for wait in RETRY_WAITS {
            if let Ok(is_pending) = self.wake().await {
                return Ok(is_pending);
            }
            tokio::time::sleep(wait).await;
        }
        self.wake().await
    }

    /// Whether the relay has some to deliver.
    async fn wake(&self) -> Result<bool, String> {
        let link = LinkState::new(Arc::clone(&self.secrets));
        let connection = tokio::task::spawn_blocking(move || {
            let holds = link.text(HOLD_WEBHOOKS_WHILE_OFFLINE_SECRET)?;
            if holds.as_deref() == Some("true") {
                link.connection()
            } else {
                Ok(None)
            }
        });
        let connection = connection.await.map_err(|error| error.to_string())?;
        let connection = connection.map_err(|error| error.message())?;
        let is_set =
            |(url, credential): &(String, String)| !url.is_empty() && !credential.is_empty();
        let Some((relay_url, credential)) = connection.filter(is_set) else {
            return Ok(false);
        };
        let id = encode_uri_component(&self.environment_id);
        let call = RelayCall {
            method: Method::POST,
            url: format!("{relay_url}/v1/environments/{id}/hooks/wake"),
            token: &credential,
            payload: None,
            timeout: TIMEOUT,
        };
        let answer = call_relay(&self.http, call, now_millis()).await;
        let answer = answer.map_err(|error| error.description)?;
        let is_pending = answer["pending"].as_bool();
        is_pending.ok_or_else(|| "The relay returned an unexpected response.".to_owned())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "work_held_webhooks_tests.rs"]
mod tests;
