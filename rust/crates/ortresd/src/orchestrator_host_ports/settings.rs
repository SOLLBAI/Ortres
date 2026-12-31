#![allow(dead_code)]

//! `ServerSettingsService` of the project and workspace services. Node owns the settings and their
//! file: each read asks it, and so does each change (OrtresdOrchestrationHost.ts).

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_orchestration::run_execution_service::RunExecutionServerSettings as _;
use ortres_protocol::message::error_defect;
use serde_json::Value;

use crate::node_calls::NodeCalls;
use crate::orchestrator_runtime::node_settings::NodeServerSettings;
use crate::project::project_service::ServerSettingsService;

const UPDATE_SETTINGS: &str = "orchestrationUpdateSettings";
/// Longer than Node gives the handler, so that a change that was made is seldom reported as failed.
const UPDATE_TIMEOUT: Duration = Duration::from_secs(45);

/// Neither an answer nor an error of it has a secret in it: Node redacts what it answers, and what
/// it fails with is not passed on.
pub struct NodeSettings(pub Arc<NodeCalls>);

impl ServerSettingsService for NodeSettings {
    fn get_settings(&self) -> BoxFuture<'_, Result<Value, Value>> {
        Box::pin(async move {
            let settings = NodeServerSettings(Arc::clone(&self.0));
            let read = settings.get_settings().await;
            read.map(Value::Object)
                .map_err(|error| error_defect("Error", &error.to_string()))
        })
    }

    fn update_settings(&self, patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
        Box::pin(async move {
            match self.0.call(UPDATE_SETTINGS, patch, UPDATE_TIMEOUT).await {
                Ok(settings) if settings.is_object() => Ok(settings),
                _ => Err(error_defect(
                    "Error",
                    "The server settings could not be changed.",
                )),
            }
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use crate::node_calls::test_link::FakeLink as _;
    use futures::StreamExt as _;
    use ortres_protocol::message::Exit;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    async fn update(answer: Exit) -> (Value, Result<Value, Value>) {
        let node = Arc::<NodeCalls>::default();
        let mut requests = node.subscribe();
        let settings = NodeSettings(Arc::clone(&node));
        let patch = json!({ "projectSettingsOverrides": { "project-1": null } });
        let (updated, request) = tokio::join!(settings.update_settings(patch), async {
            let request = requests.next().await.unwrap().unwrap().remove(0);
            node.answer(request["id"].as_u64().unwrap(), answer);
            request
        });
        (request, updated)
    }

    #[tokio::test]
    async fn has_node_change_the_settings() {
        let settings = json!({ "projectSettingsOverrides": {} });
        let (request, updated) = update(Exit::Success(settings.clone())).await;
        assert_eq!(request["tag"], json!(UPDATE_SETTINGS));
        assert_eq!(
            request["payload"],
            json!({ "projectSettingsOverrides": { "project-1": null } })
        );
        assert_eq!(updated, Ok(settings));
    }

    #[tokio::test]
    async fn fails_when_node_did_not_change_them_without_its_reason() {
        let (_, updated) = update(Exit::fail(json!("secret-value"))).await;
        assert!(!updated.unwrap_err().to_string().contains("secret-value"));
        let (_, updated) = update(Exit::Success(Value::Null)).await;
        assert!(updated.is_err());
        let unconnected = NodeSettings(Arc::default());
        assert!(unconnected.update_settings(json!({})).await.is_err());
        assert!(unconnected.get_settings().await.is_err());
    }
}
