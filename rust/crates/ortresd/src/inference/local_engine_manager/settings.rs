#![allow(dead_code)]

//! What the manager needs of `ServerSettingsService` and the live `InferenceServerRegistry`. Both
//! are Node's, which answers `localEngineSettings`
//! (apps/server/src/ortresd/OrtresdLocalEngines.ts) without sending any server's key.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::node_calls::NodeCalls;

pub const LOCAL_ENGINE_SETTINGS: &str = "localEngineSettings";
/// Under the 40 seconds Node gives a handler.
const TIMEOUT: Duration = Duration::from_secs(35);

/// An entry of the `inferenceServers` settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredServer {
    pub id: String,
    pub base_url: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EngineSettings {
    /// Variables Node repaired at start-up, as from a login shell: where the engines are found.
    pub environment: Vec<(String, String)>,
    /// `None` when the settings could not be read, which is not the same as no servers.
    pub inference_servers: Option<Vec<RegisteredServer>>,
}

/// One `inferenceServers` entry of a settings patch.
#[derive(Debug, Clone, PartialEq)]
pub enum ServerUpdate {
    /// `{ ...current, enabled: true }`.
    Enable {
        id: String,
    },
    Add {
        id: String,
        server: Value,
    },
}

pub trait LocalEngineSettings: Send + Sync {
    /// `getSettings`.
    fn get_settings(&self) -> BoxFuture<'static, EngineSettings>;
    /// `updateSettings`, whose failure is ignored.
    fn update_settings(&self, update: ServerUpdate) -> BoxFuture<'static, ()>;
    /// `InferenceServerRegistry.refresh`.
    fn refresh(&self, id: String) -> BoxFuture<'static, ()>;
}

pub struct NodeLocalEngineSettings {
    node: Arc<NodeCalls>,
}

impl NodeLocalEngineSettings {
    pub fn new(node: Arc<NodeCalls>) -> Self {
        Self { node }
    }

    fn call(&self, payload: Value) -> BoxFuture<'static, Option<Value>> {
        let node = Arc::clone(&self.node);
        Box::pin(async move {
            let answer = node.call(LOCAL_ENGINE_SETTINGS, payload, TIMEOUT).await;
            answer.ok()
        })
    }
}

fn read_settings(answer: &Value) -> EngineSettings {
    let environment = answer["environment"].as_object().into_iter().flatten();
    let servers = answer["inferenceServers"].as_array();
    EngineSettings {
        environment: environment
            .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
            .collect(),
        inference_servers: servers.and_then(|servers| {
            let read = servers.iter().map(|server| {
                Some(RegisteredServer {
                    id: server["id"].as_str()?.to_owned(),
                    base_url: server["baseUrl"].as_str()?.to_owned(),
                    enabled: server["enabled"].as_bool()?,
                })
            });
            read.collect()
        }),
    }
}

impl LocalEngineSettings for NodeLocalEngineSettings {
    fn get_settings(&self) -> BoxFuture<'static, EngineSettings> {
        let answer = self.call(json!({ "op": "get" }));
        Box::pin(async move { answer.await.as_ref().map(read_settings).unwrap_or_default() })
    }

    fn update_settings(&self, update: ServerUpdate) -> BoxFuture<'static, ()> {
        let answer = self.call(match update {
            ServerUpdate::Enable { id } => json!({ "op": "enable", "id": id }),
            ServerUpdate::Add { id, server } => json!({ "op": "add", "id": id, "server": server }),
        });
        Box::pin(async move {
            answer.await;
        })
    }

    fn refresh(&self, id: String) -> BoxFuture<'static, ()> {
        let answer = self.call(json!({ "op": "refresh", "id": id }));
        Box::pin(async move {
            answer.await;
        })
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::project::project_clone_node::test_node::{died, start};
    use ortres_protocol::Exit;

    #[tokio::test]
    async fn asks_node() {
        let node = start(|_, payload| {
            Exit::Success(if payload["op"] == "get" {
                json!({
                    "environment": { "PATH": "/opt/bin" },
                    "inferenceServers": [
                        { "id": "mine", "baseUrl": "http://127.0.0.1:1234/v1", "enabled": false },
                    ],
                })
            } else {
                Value::Null
            })
        });
        let settings = NodeLocalEngineSettings::new(Arc::clone(&node.node));
        let read = settings.get_settings().await;
        assert_eq!(
            read.environment,
            [("PATH".to_owned(), "/opt/bin".to_owned())]
        );
        let mine = RegisteredServer {
            id: "mine".to_owned(),
            base_url: "http://127.0.0.1:1234/v1".to_owned(),
            enabled: false,
        };
        assert_eq!(read.inference_servers, Some(vec![mine]));
        let (id, server) = ("local-vllm".to_owned(), json!({ "enabled": true }));
        settings
            .update_settings(ServerUpdate::Add { id, server })
            .await;
        let id = "mine".to_owned();
        settings.update_settings(ServerUpdate::Enable { id }).await;
        settings.refresh("mine".to_owned()).await;
        let asked = [
            json!({ "op": "get" }),
            json!({ "op": "add", "id": "local-vllm", "server": { "enabled": true } }),
            json!({ "op": "enable", "id": "mine" }),
            json!({ "op": "refresh", "id": "mine" }),
        ];
        assert_eq!(
            node.asked(),
            asked.map(|payload| (LOCAL_ENGINE_SETTINGS.to_owned(), payload)),
        );
    }

    #[tokio::test]
    async fn a_node_that_fails_is_not_a_node_without_servers() {
        let node = start(|_, _| died());
        for node in [Arc::clone(&node.node), Arc::default()] {
            let settings = NodeLocalEngineSettings::new(node);
            assert_eq!(settings.get_settings().await.inference_servers, None);
            settings.refresh("mine".to_owned()).await;
        }
        let none = json!({ "environment": {}, "inferenceServers": [] });
        assert_eq!(read_settings(&none).inference_servers, Some(Vec::new()));
        // Node answered, but could not read its settings.
        let unread = json!({ "environment": {}, "inferenceServers": null });
        assert_eq!(read_settings(&unread).inference_servers, None);
    }
}
