//! The records that every new run of a message has.

use crate::orchestrator::message::ChosenDispatch;
use crate::orchestrator::prelude::*;

/// The ids of a run that a message starts or queues.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NewRunIds<'a> {
    pub thread_id: &'a str,
    pub run_id: &'a str,
    pub attempt_id: &'a str,
    pub root_node_id: &'a str,
    pub provider_instance_id: &'a str,
    pub provider_thread_id: &'a str,
}

impl NewRunIds<'_> {
    /// `attempt`: the first one of the run.
    pub(crate) fn attempt(&self) -> Value {
        json!({
            "id": self.attempt_id,
            "runId": self.run_id,
            "attemptOrdinal": 1,
            "rootNodeId": self.root_node_id,
            "providerInstanceId": self.provider_instance_id,
            "providerThreadId": self.provider_thread_id,
            "providerTurnId": null,
            "reason": "initial",
            "status": "pending",
            "startedAt": null,
            "completedAt": null,
        })
    }

    /// `rootNode`.
    pub(crate) fn root_node(&self, checkpoint_scope: Option<&Value>) -> Value {
        json!({
            "id": self.root_node_id,
            "threadId": self.thread_id,
            "runId": self.run_id,
            "parentNodeId": null,
            "rootNodeId": self.root_node_id,
            "kind": "root_turn",
            "status": "pending",
            "countsForRun": true,
            "providerThreadId": self.provider_thread_id,
            "providerTurnId": null,
            "nativeItemRef": null,
            "runtimeRequestId": null,
            "checkpointScopeId": checkpoint_scope.map(|scope| scope["id"].clone()),
            "startedAt": null,
            "completedAt": null,
        })
    }

    /// An event about the run, without its `id`.
    pub(crate) fn event(&self, event_type: &str, occurred_at: &str, payload: &Value) -> Value {
        json!({
            "type": event_type,
            "threadId": self.thread_id,
            "runId": self.run_id,
            "nodeId": self.root_node_id,
            "providerInstanceId": self.provider_instance_id,
            "occurredAt": occurred_at,
            "payload": payload,
        })
    }
}

/// The fields of `command` that are set, in this order.
pub(crate) fn picked(command: &Value, fields: &[&str]) -> Value {
    let mut picked = json!({});
    for field in fields {
        if let Some(value) = command.get(*field) {
            picked[*field] = value.clone();
        }
    }
    picked
}

/// Who sent the message: the head of its message record and of its turn item.
pub(crate) fn sender_fields(command: &Value) -> Value {
    picked(
        command,
        &[
            "createdBy",
            "creationSource",
            "scheduledTaskId",
            "senderThreadId",
            "linkedSender",
            "idleCompaction",
        ],
    )
}

/// The fields a run takes from `command` as they are.
pub(crate) fn run_origin_fields(command: &Value) -> Value {
    picked(
        command,
        &[
            "sourcePlanRef",
            "restartContinuationOfRunId",
            "manualContinuationOfRunId",
            "usageLimitContinuationOfRunId",
        ],
    )
}

impl ChosenDispatch {
    /// `message`, of the run in `ids`.
    pub(crate) fn message(&self, command: &Value, ids: &NewRunIds<'_>, now: &str) -> Value {
        let mut message = sender_fields(command);
        if self.follows_thread_selection {
            message["followsThreadSelection"] = json!(true);
        }
        message = spread(
            &message,
            json!({
                "id": command["messageId"],
                "threadId": ids.thread_id,
                "runId": ids.run_id,
                "nodeId": ids.root_node_id,
                "role": "user",
                "text": self.dispatch_text,
                "attachments": command["attachments"],
                "streaming": false,
                "createdAt": now,
                "updatedAt": now,
            }),
        );
        message = spread(&message, picked(command, &["context"]));
        message = spread(
            &message,
            optional("delegatedCompletion", self.delegated_completion.clone()),
        );
        spread(
            &message,
            optional("notification", self.notification.clone()),
        )
    }
}
