#![allow(clippy::result_large_err, clippy::type_complexity)]

//! What the ACP Registry adapters of a thread are connected with.

use std::collections::HashSet;

use futures::future::ready;
use ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator::AcpRegistryRuntimeCoordinator;
use ortres_provider::provider_core::server_provider_host::ProviderHostPaths;
use ortres_shared::node_runtime::SelfInvocation;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::task::JoinSet;

#[path = "acp_registry_sign_in_pty.rs"]
pub(crate) mod pty;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConnectPaths {
    pub(crate) cwd: String,
    pub(crate) base_dir: String,
    pub(crate) state_dir: String,
    pub(crate) provider_status_cache_dir: String,
    pub(crate) attachments_dir: String,
}

#[derive(Deserialize)]
pub(crate) struct ConnectSelfInvocation {
    command: String,
    #[serde(default)]
    entrypoint: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConnectPayload {
    pub(crate) paths: ConnectPaths,
    pub(crate) self_invocation: ConnectSelfInvocation,
    /// Subagent threads stored before short ids, which keep their stored id.
    pub(crate) legacy_subagent_thread_ids: HashSet<String>,
    /// Whether Node logs native events.
    pub(crate) native_events: bool,
}

impl From<ConnectPaths> for ProviderHostPaths {
    fn from(paths: ConnectPaths) -> Self {
        Self {
            cwd: paths.cwd,
            base_dir: paths.base_dir,
            state_dir: paths.state_dir,
            provider_status_cache_dir: paths.provider_status_cache_dir,
            attachments_dir: paths.attachments_dir,
        }
    }
}

impl From<ConnectSelfInvocation> for SelfInvocation {
    fn from(invocation: ConnectSelfInvocation) -> Self {
        Self {
            command: invocation.command,
            entrypoint: invocation.entrypoint,
        }
    }
}

/// Sends what the agents of an instance publish: their commands, options and sign-in links.
pub(crate) fn watch_instance(
    coordinator: &AcpRegistryRuntimeCoordinator,
    instance_id: &str,
    watches: &mut JoinSet<()>,
    send: impl Fn(Value) + Clone + Send + Sync + 'static,
) {
    let publish = |tag: &'static str, name: &'static str| {
        let (send, id) = (send.clone(), instance_id.to_owned());
        move |value: Value| {
            let mut update = Map::new();
            update.insert("_tag".to_owned(), json!(tag));
            update.insert("instanceId".to_owned(), json!(id));
            update.insert(name.to_owned(), value);
            send(Value::Object(update));
            ready(())
        }
    };
    let (commands_of, id) = (coordinator.clone(), instance_id.to_owned());
    let commands = publish("AvailableCommands", "commands");
    watches.spawn(async move { commands_of.watch_available_commands(&id, commands).await });
    let (configuration_of, id) = (coordinator.clone(), instance_id.to_owned());
    let configuration = publish("LiveConfiguration", "configuration");
    watches.spawn(async move {
        configuration_of
            .watch_live_configuration(&id, configuration)
            .await;
    });
    let (action_of, id) = (coordinator.clone(), instance_id.to_owned());
    let action = publish("UrlAuthAction", "action");
    watches.spawn(async move {
        action_of
            .watch_url_auth_action(&id, move |update: Option<Value>| {
                action(update.unwrap_or_default())
            })
            .await;
    });
}
