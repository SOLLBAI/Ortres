#![allow(dead_code)]

//! What Node is told of a write ortresd made, so that everything Node does after one of its own
//! still happens there.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::TryRecvError;

use crate::node_calls::{NodeCallError, NodeCalls};

const NODE_TIMEOUT: Duration = Duration::from_secs(10);
const RETRIES: usize = 5;
const RETRY_AFTER: Duration = Duration::from_secs(1);

/// The call that reports `method`. `merges` was subscribed before the write: the service has
/// published the merge it confirmed by the time it answers.
pub(super) fn report(
    method: &str,
    input: &Value,
    mut reference: Value,
    succeeded: bool,
    mut merges: Receiver<Value>,
) -> (&'static str, Value) {
    reference["succeeded"] = json!(succeeded);
    if method != "pullRequests.runAction" {
        return ("pullRequestWritten", reference);
    }
    reference["stack"] = json!(input.get("stackNumber").is_some());
    loop {
        match merges.try_recv() {
            Ok(merge) => {
                let same = ["projectId", "repository", "number"]
                    .iter()
                    .all(|key| merge[key] == reference[key]);
                if same && !merge["mergedAt"].is_null() {
                    reference["mergedAt"] = merge["mergedAt"].clone();
                }
            }
            Err(TryRecvError::Lagged(_)) => {}
            Err(TryRecvError::Empty | TryRecvError::Closed) => break,
        }
    }
    ("pullRequestActed", reference)
}

/// Whether Node never got to answer, so that the report may go out again.
fn undelivered(answer: &Result<Value, NodeCallError>) -> bool {
    matches!(
        answer,
        Err(NodeCallError::NotConnected | NodeCallError::Busy | NodeCallError::Disconnected)
    )
}

/// Reports a write. The write stands whatever comes of it, so a report Node was not there for goes
/// out again behind the answer.
pub(super) async fn tell(node: &Arc<NodeCalls>, (tag, report): (&'static str, Value)) {
    if !undelivered(&node.call(tag, report.clone(), NODE_TIMEOUT).await) {
        return;
    }
    let node = Arc::clone(node);
    tokio::spawn(async move {
        for _ in 0..RETRIES {
            tokio::time::sleep(RETRY_AFTER).await;
            if !undelivered(&node.call(tag, report.clone(), NODE_TIMEOUT).await) {
                return;
            }
        }
        tracing::warn!(tag, "Node was not told of a pull request write");
    });
}
