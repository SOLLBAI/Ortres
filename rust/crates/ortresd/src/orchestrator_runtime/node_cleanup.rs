#![allow(dead_code)]

//! `ResourceOwners` of the orchestrator. Which process holds a terminal, a tab or a device is
//! Node's to know, so Node's own services close them (apps/server/src/ortresd/OrtresdThreadCleanup.ts).

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_orchestration::resource_cleanup_service::{
    DeviceCloseInput, DeviceSession, ResourceOwners, TerminalCloseInput,
};
use ortres_protocol::message::error_defect;
use serde_json::{Value, json};

use crate::node_calls::NodeCalls;
use crate::scheduled_tasks::host::SCHEDULED_TASKS;

const CLEANUP: &str = "orchestrationCleanup";
/// Longer than Node gives the request itself.
const TIMEOUT: Duration = Duration::from_secs(45);

pub struct NodeCleanup(pub Arc<NodeCalls>);

impl NodeCleanup {
    /// Fails unless Node says that it is done: the effect is tried again then.
    async fn close(&self, resource: &str, thread_id: String) -> Result<(), Value> {
        let request = json!({ "resource": resource, "threadId": thread_id });
        match self.0.call(CLEANUP, request, TIMEOUT).await {
            Ok(Value::Null) => Ok(()),
            Ok(Value::String(reason)) => Err(error_defect("Error", &reason)),
            Ok(_) => Err(error_defect("Error", "Node's answer cannot be read.")),
            Err(_) => Err(error_defect("Error", "Node did not answer.")),
        }
    }
}

impl ResourceOwners for NodeCleanup {
    fn delete_scheduled_tasks_for_thread(
        &self,
        thread_id: String,
    ) -> BoxFuture<'_, Result<(), Value>> {
        Box::pin(async move {
            // Until they are active here, Node knows whose they are.
            let Some(hosted) = SCHEDULED_TASKS.get() else {
                return self.close("scheduled-tasks", thread_id).await;
            };
            let deleted = hosted
                .run(async move |service| service.delete_for_thread(&thread_id).await)
                .await;
            match deleted {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(error_defect("Error", &error.message)),
                Err(_) => Err(error_defect("Error", "The scheduled tasks were stopped.")),
            }
        })
    }

    fn close_terminals(&self, input: TerminalCloseInput) -> BoxFuture<'_, Result<(), Value>> {
        Box::pin(self.close("terminal", input.thread_id))
    }

    fn close_previews(&self, thread_id: String) -> BoxFuture<'_, Result<(), Value>> {
        Box::pin(self.close("preview", thread_id))
    }

    /// One stand-in for all of the thread's devices: Node lists them when it closes them.
    fn device_sessions_for_thread(&self, _thread_id: String) -> BoxFuture<'_, Vec<DeviceSession>> {
        let all = DeviceSession {
            host_id: String::new(),
            device_id: String::new(),
        };
        Box::pin(std::future::ready(vec![all]))
    }

    fn close_device(&self, input: DeviceCloseInput) -> BoxFuture<'_, Result<(), Value>> {
        Box::pin(self.close("device", input.thread_id))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use crate::node_calls::test_link::FakeLink as _;
    use futures::StreamExt as _;
    use ortres_protocol::message::Exit;
    use pretty_assertions::assert_eq;

    use super::*;

    async fn close_previews(answer: Exit) -> (Result<(), Value>, Value) {
        let node = Arc::<NodeCalls>::default();
        let mut requests = node.subscribe();
        let cleanup = NodeCleanup(Arc::clone(&node));
        tokio::join!(cleanup.close_previews("thread-1".to_owned()), async {
            let request = requests.next().await.unwrap().unwrap().remove(0);
            node.answer(request["id"].as_u64().unwrap(), answer);
            request["payload"].clone()
        })
    }

    #[tokio::test]
    async fn is_done_only_when_node_says_so() {
        let (done, request) = close_previews(Exit::Success(Value::Null)).await;
        assert_eq!(done, Ok(()));
        assert_eq!(
            request,
            json!({ "resource": "preview", "threadId": "thread-1" })
        );
        let (failed, _) = close_previews(Exit::Success(json!("still open"))).await;
        assert_eq!(failed, Err(error_defect("Error", "still open")));
        let (died, _) = close_previews(Exit::die("defect")).await;
        assert!(died.is_err());
        let unconnected = NodeCleanup(Arc::default());
        assert!(
            unconnected
                .close_terminals(TerminalCloseInput {
                    thread_id: "thread-1".to_owned(),
                    delete_history: true,
                })
                .await
                .is_err()
        );
    }
}
