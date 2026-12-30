//! The ChatGPT connections of managed Codex in a server without Node, one for each instance. Its
//! controller, the runtime of its sessions and the token helper share it: a refresh token works
//! once.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::future::{BoxFuture, FutureExt as _, Shared};
use ortres_provider::provider_core::server_provider_auth_flow::ProviderAuthScope;

use super::chat_gpt::{ChatGptOwners, Endpoints, Kept, endpoints, keep};
use super::{join_all, lock};
use crate::auth_server_secret_store::ServerSecretStore;
use crate::provider::codex_chat_gpt_auth::ChatGptAuthClient;
use crate::provider::codex_chat_gpt_auth::address::ChatGptAuth;
use crate::provider::provider_instance_registry::Scope;

#[derive(Default)]
struct Connections {
    of_instances: HashMap<String, ChatGptAuth>,
    /// Those of instances that are gone, whose token may still be being renewed.
    ending: Vec<Shared<BoxFuture<'static, ()>>>,
}

/// No `Debug`: its connections hold tokens.
#[derive(Clone)]
pub struct OwnChatGpt {
    secrets: Arc<ServerSecretStore>,
    environment_id: String,
    return_url: String,
    client: ChatGptAuthClient,
    /// `None` where this build may not reach the real OpenAI.
    endpoints: Option<Endpoints>,
    connections: Arc<Mutex<Connections>>,
}

impl OwnChatGpt {
    /// `origin`: where a browser on this machine finds this server.
    pub fn new(secrets: Arc<ServerSecretStore>, environment_id: &str, origin: &str) -> Self {
        let client = ChatGptAuthClient::live();
        Self::with(secrets, environment_id, origin, client, endpoints().ok())
    }

    /// One that signs nobody in: every request of it fails on this machine.
    #[cfg(test)]
    pub(crate) fn offline(secrets: Arc<ServerSecretStore>) -> Self {
        let nowhere = || Some("http://127.0.0.1:9".to_owned());
        let endpoints = Endpoints {
            discovery_url: nowhere(),
            resource: nowhere(),
        };
        let client = ChatGptAuthClient::live();
        Self::with(
            secrets,
            "offline",
            "http://127.0.0.1",
            client,
            Some(endpoints),
        )
    }

    fn with(
        secrets: Arc<ServerSecretStore>,
        environment_id: &str,
        origin: &str,
        client: ChatGptAuthClient,
        endpoints: Option<Endpoints>,
    ) -> Self {
        Self {
            secrets,
            environment_id: environment_id.to_owned(),
            return_url: format!("{origin}/welcome"),
            client,
            endpoints,
            connections: Arc::default(),
        }
    }

    /// Makes the connection of an instance that lives as long as `scope`.
    pub async fn keep(&self, instance_id: &str, scope: &Scope) -> Result<(), String> {
        let endpoints = self.endpoints.clone();
        let endpoints = endpoints.ok_or("This build signs in only at a fake OpenAI")?;
        let sign_in = ProviderAuthScope::make();
        let kept = Kept {
            instance_id,
            secrets: Arc::clone(&self.secrets),
            environment_id: &self.environment_id,
            return_url: self.return_url.clone(),
        };
        let made = keep(kept, self.client.clone(), endpoints, &sign_in).await;
        let auth = made.map_err(|error| error.detail)?;
        lock(&self.connections)
            .of_instances
            .insert(instance_id.to_owned(), auth);
        let (connections, instance_id) = (Arc::clone(&self.connections), instance_id.to_owned());
        scope
            .add_finalizer(move || async move {
                let ended = lock(&connections).of_instances.remove(&instance_id);
                if let Some(auth) = ended {
                    let settled = async move { auth.settled().await }.boxed().shared();
                    tokio::spawn(settled.clone());
                    let mut connections = lock(&connections);
                    connections.ending.retain(|ending| ending.peek().is_none());
                    connections.ending.push(settled);
                }
                sign_in.close().await;
            })
            .await;
        Ok(())
    }

    pub fn owners(&self) -> ChatGptOwners {
        let connections = Arc::clone(&self.connections);
        Arc::new(move |instance_id| lock(&connections).of_instances.get(instance_id).cloned())
    }

    /// Waits until every renewed token is saved.
    pub async fn settled(&self) {
        let (running, ending) = {
            let connections = lock(&self.connections);
            let running: Vec<ChatGptAuth> = connections.of_instances.values().cloned().collect();
            (running, connections.ending.clone())
        };
        tokio::join!(
            join_all(running.iter().map(ChatGptAuth::settled)),
            join_all(ending)
        );
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "own_chat_gpt_tests.rs"]
mod tests;
