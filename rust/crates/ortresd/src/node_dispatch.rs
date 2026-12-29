//! The one bridge to the commands Node still dispatches (`OrtresdDispatch.ts`). Each request
//! carries its own command id, so Node's command receipts apply a repeat only once.
#![allow(clippy::result_large_err)]

use std::fmt;
use std::time::Duration;

use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use serde_json::{Value, json};

use crate::methods::{HandBack, hand_back_because};
use crate::node_calls::{NodeCallError, NodeCalls};

pub const TAG: &str = "orchestrationDispatch";
const READY_TIMEOUT: Duration = Duration::from_secs(10);
const DISPATCH_TIMEOUT: Duration = Duration::from_secs(120);

/// Why a command was not applied, or why that is not known.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeRefusal {
    pub message: String,
    /// Node's error as `Schema.Defect` sends it. Boxed to keep the error small.
    pub defect: Box<Value>,
    pub conflicting_project_id: Option<String>,
    /// The request reached Node and no answer came back, so it may have been applied.
    pub outcome_unknown: bool,
}

impl NodeRefusal {
    fn unanswered(message: &str, outcome_unknown: bool) -> Self {
        Self {
            message: message.to_owned(),
            defect: Box::new(error_defect("Error", message)),
            conflicting_project_id: None,
            outcome_unknown,
        }
    }

    fn read(answer: &Value) -> Result<Value, Self> {
        if let Some(value) = answer.get("ok") {
            return Ok(value.clone());
        }
        let error = &answer["error"];
        let Some(message) = error["message"].as_str() else {
            return Err(Self::unanswered(UNCONFIRMED, true));
        };
        Err(Self {
            message: message.to_owned(),
            defect: Box::new(error["defect"].clone()),
            conflicting_project_id: error["conflictingProjectId"].as_str().map(str::to_owned),
            outcome_unknown: false,
        })
    }
}

impl fmt::Display for NodeRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for NodeRefusal {}

const UNCONFIRMED: &str = "The server did not confirm the change. Check before trying again.";

pub async fn dispatch(node: &NodeCalls, op: &str, input: Value) -> Result<Value, NodeRefusal> {
    dispatch_within(node, op, input, DISPATCH_TIMEOUT).await
}

/// [`dispatch`] for a command that may take longer, as a launch that prepares worktrees.
pub async fn dispatch_within(
    node: &NodeCalls,
    op: &str,
    input: Value,
    timeout: Duration,
) -> Result<Value, NodeRefusal> {
    let payload = json!({ "op": op, "input": input });
    match node.call(TAG, payload, timeout).await {
        Ok(answer) => NodeRefusal::read(&answer),
        Err(NodeCallError::NotConnected | NodeCallError::Busy) => Err(NodeRefusal::unanswered(
            "The server could not be reached.",
            false,
        )),
        Err(NodeCallError::Disconnected | NodeCallError::TimedOut) => {
            Err(NodeRefusal::unanswered(UNCONFIRMED, true))
        }
        // The dispatcher died, after whatever it had committed.
        Err(NodeCallError::Failed(_)) => Err(NodeRefusal::unanswered(UNCONFIRMED, false)),
    }
}

/// Asked before a method writes anything: without a dispatcher the whole request is Node's.
pub async fn ready(node: &NodeCalls) -> Result<(), Failure> {
    let answer = node
        .call(TAG, json!({ "op": "ready" }), READY_TIMEOUT)
        .await;
    match answer {
        Ok(answer) if answer.get("ok").is_some() => Ok(()),
        _ => Err(hand_back_because(HandBack::NodeCall)),
    }
}

/// [`ready`] for a method that writes with Git alone. A server without Node has no dispatcher, and
/// lets these go on.
pub async fn ready_for_git(node: &NodeCalls) -> Result<(), Failure> {
    let asked = json!({ "op": "ready", "for": "git" });
    if let Some(answer) = node.ask_here(TAG, &asked)
        && answer.await.is_ok_and(|answer| answer.get("ok").is_some())
    {
        return Ok(());
    }
    ready(node).await
}

/// Whether `payload` is the question of [`ready_for_git`].
pub fn is_ready_for_git(payload: &Value) -> bool {
    payload["op"] == "ready" && payload["for"] == "git"
}

#[cfg(test)]
#[path = "node_dispatch_tests.rs"]
mod tests;
