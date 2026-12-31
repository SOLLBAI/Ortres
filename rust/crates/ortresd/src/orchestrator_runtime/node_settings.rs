#![allow(dead_code)]

//! `ServerSettingsService` of the orchestrator: Node owns the settings, so each read asks it
//! (apps/server/src/ortresd/OrtresdOrchestration.ts).

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_orchestration::provider_commit_batch::BoxError;
use ortres_orchestration::run_execution_service::RunExecutionServerSettings;
use ortres_shared::server_settings::ServerSettings;
use serde_json::{Value, json};

use crate::node_calls::NodeCalls;

const SETTINGS: &str = "orchestrationSettings";
const TIMEOUT: Duration = Duration::from_secs(10);

/// The settings as Node applies them, without the secrets in them: a saved one reads as empty.
pub struct NodeServerSettings(pub Arc<NodeCalls>);

fn unreadable(reason: &str) -> BoxError {
    let message = format!("The server settings could not be read: {reason}");
    Arc::new(std::io::Error::other(message))
}

impl RunExecutionServerSettings for NodeServerSettings {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        Box::pin(async move {
            match self.0.call(SETTINGS, json!({}), TIMEOUT).await {
                Ok(Value::Object(settings)) => Ok(settings),
                Ok(_) => Err(unreadable("Node's answer is not an object")),
                Err(_) => Err(unreadable("Node did not answer")),
            }
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::node_calls::test_link::FakeLink as _;
    use futures::StreamExt as _;
    use ortres_protocol::message::Exit;
    use pretty_assertions::assert_eq;

    async fn read(answer: Exit) -> Result<ServerSettings, String> {
        let node = Arc::<NodeCalls>::default();
        let mut requests = node.subscribe();
        let settings = NodeServerSettings(Arc::clone(&node));
        let (read, ()) = tokio::join!(settings.get_settings(), async {
            let request = requests.next().await.unwrap().unwrap().remove(0);
            assert_eq!(request["tag"], json!(SETTINGS));
            node.answer(request["id"].as_u64().unwrap(), answer);
        });
        read.map_err(|error| error.to_string())
    }

    #[tokio::test]
    async fn reads_nodes_settings_and_never_guesses_them() {
        let settings = json!({ "promptSuggestionsEnabled": true });
        let read_back = read(Exit::Success(settings.clone())).await.unwrap();
        assert_eq!(Value::Object(read_back), settings);
        assert!(read(Exit::Success(Value::Null)).await.is_err());
        assert!(
            read(Exit::fail(json!("secret-value")))
                .await
                .is_err_and(|error| { !error.contains("secret-value") })
        );
        let unconnected = NodeServerSettings(Arc::default());
        assert!(unconnected.get_settings().await.is_err());
    }
}
