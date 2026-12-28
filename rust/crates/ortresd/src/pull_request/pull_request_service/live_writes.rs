#![allow(dead_code)]

//! What Node is told of a write ortresd made, so that everything Node does after one of its own
//! still happens there.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::TryRecvError;

use super::live::NODE_TIMEOUT;
use super::live::refreshes::Refreshes;
use crate::node_calls::{NodeCallError, NodeCalls};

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
    if method == "pullRequests.setFilesViewed" {
        // Says nothing about the pull request itself, whose readers are left alone.
        let old = json!({ "reference": reference, "filesViewedOnly": true });
        return ("pullRequestsInvalidated", old);
    }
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

/// Whether Node would raise its revision on the report. It does so on a refused action too.
fn wakes_readers(tag: &str, report: &Value) -> bool {
    tag == "pullRequestActed" || (tag == "pullRequestWritten" && report["succeeded"] == true)
}

/// Reports a write. The write stands whatever comes of it, so a report Node was not there for goes
/// out again behind the answer. Node raises the revision; only where it never took the report are
/// the readers here woken without it.
pub(super) async fn tell(
    node: &Arc<NodeCalls>,
    refreshes: &'static Refreshes,
    (tag, report): (&'static str, Value),
) {
    let mut answer = node.call(tag, report.clone(), NODE_TIMEOUT).await;
    if !undelivered(&answer) {
        if answer.is_err() && wakes_readers(tag, &report) {
            refreshes.raise_unreported();
        }
        return;
    }
    let node = Arc::clone(node);
    tokio::spawn(async move {
        for _ in 0..RETRIES {
            tokio::time::sleep(RETRY_AFTER).await;
            answer = node.call(tag, report.clone(), NODE_TIMEOUT).await;
            if !undelivered(&answer) {
                break;
            }
        }
        if answer.is_err() {
            tracing::warn!(tag, "Node was not told of a pull request write");
            if wakes_readers(tag, &report) {
                refreshes.raise_unreported();
            }
        }
    });
}
