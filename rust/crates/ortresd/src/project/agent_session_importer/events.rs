//! The events an import writes, as encoded JSON.

use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::IMPORT_EVENT_PREFIX;
use super::inputs::{AgentSessionThread, HistoryMessage, HistoryRole, SessionWorktree};

/// `messageEvents`.
pub fn message_events(thread_id: &str, index: usize, message: &HistoryMessage) -> Vec<Value> {
    let suffix = format!("{index:06}");
    let message_id = format!("{thread_id}:{suffix}");
    let turn_item_id = format!("{IMPORT_EVENT_PREFIX}:turn-item:{thread_id}:{suffix}");
    let at = &message.created_at;
    let turn_item_event = |fields: Value| {
        let mut payload = json!({
            "id": turn_item_id,
            "threadId": thread_id,
            "runId": null,
            "nodeId": null,
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": index + 1,
            "status": "completed",
            "title": null,
            "startedAt": at,
            "completedAt": at,
            "updatedAt": at,
        });
        if let (Value::Object(payload), Value::Object(fields)) = (&mut payload, fields) {
            payload.extend(fields);
        }
        json!({
            "id": turn_item_id,
            "type": "turn-item.updated",
            "threadId": thread_id,
            "occurredAt": at,
            "payload": payload,
        })
    };
    let (created_by, turn_item) = match message.role {
        HistoryRole::Reasoning => {
            return vec![turn_item_event(json!({
                "type": "reasoning",
                "text": message.text,
                "streaming": false,
            }))];
        }
        HistoryRole::User => (
            "user",
            json!({
                "createdBy": "user",
                "creationSource": "server",
                "type": "user_message",
                "messageId": message_id,
                "inputIntent": "turn_start",
                "text": message.text,
                "attachments": [],
            }),
        ),
        HistoryRole::Assistant => (
            "agent",
            json!({
                "type": "assistant_message",
                "messageId": message_id,
                "text": message.text,
                "streaming": false,
            }),
        ),
    };
    let message_event = json!({
        "id": format!("{IMPORT_EVENT_PREFIX}:message:{thread_id}:{suffix}"),
        "type": "message.updated",
        "threadId": thread_id,
        "occurredAt": at,
        "payload": {
            "createdBy": created_by,
            "creationSource": "server",
            "id": message_id,
            "threadId": thread_id,
            "runId": null,
            "nodeId": null,
            "role": message.role.as_str(),
            "text": message.text,
            "attachments": [],
            "streaming": false,
            "createdAt": at,
            "updatedAt": at,
        },
    });
    vec![message_event, turn_item_event(turn_item)]
}

/// What the events of an imported thread are made of.
#[derive(Clone, Copy)]
pub struct ImportedThread<'a> {
    pub thread_id: &'a str,
    pub project_id: &'a str,
    pub provider_thread_id: &'a str,
    pub native_thread_id: &'a str,
    pub model: &'a str,
    pub runtime_mode: &'a str,
    pub thread: &'a AgentSessionThread,
    pub worktree: Option<&'a SessionWorktree>,
}

impl ImportedThread<'_> {
    /// The thread, a notice of what was left out, its messages, then its provider thread.
    pub fn events(self) -> Vec<Value> {
        let thread = self.thread;
        let mut events = vec![self.created()];
        if thread.omitted_message_count > 0 {
            events.push(self.history_truncated());
        }
        for (index, message) in thread.messages.iter().enumerate() {
            events.extend(message_events(self.thread_id, index, message));
        }
        events.push(self.provider_thread());
        events
    }

    fn created(self) -> Value {
        let Self {
            thread, thread_id, ..
        } = self;
        let title = match js_trim(&thread.title) {
            "" => "Untitled thread",
            _ => &thread.title,
        };
        json!({
            "id": format!("{IMPORT_EVENT_PREFIX}:thread:{thread_id}:created"),
            "type": "thread.created",
            "threadId": thread_id,
            "providerInstanceId": thread.provider_instance_id,
            "occurredAt": thread.created_at,
            "payload": {
                "createdBy": "system",
                "creationSource": "server",
                "id": thread_id,
                "projectId": self.project_id,
                "title": title,
                "providerInstanceId": thread.provider_instance_id,
                "modelSelection": {
                    "instanceId": thread.provider_instance_id,
                    "model": self.model,
                },
                "runtimeMode": self.runtime_mode,
                "interactionMode": "default",
                "branch": self.worktree.and_then(|worktree| worktree.branch.as_ref()),
                "worktreePath": self.worktree.map(|worktree| &worktree.path),
                "linkedPullRequest": null,
                "branchPullRequest": null,
                "activeProviderThreadId": self.provider_thread_id,
                "historyOrigin": "v1_import",
                "lineage": {
                    "parentThreadId": null,
                    "relationshipToParent": null,
                    "rootThreadId": thread_id,
                },
                "forkedFrom": null,
                "createdAt": thread.created_at,
                "updatedAt": thread.updated_at,
                "archivedAt": null,
                "settledOverride": "settled",
                "settledAt": thread.updated_at,
                "unsettledAt": null,
                "snoozedUntil": null,
                "snoozedAt": null,
                "pinnedAt": null,
                "pinOrderKey": null,
                "activeOrderKey": null,
                "lastVisitedAt": null,
                "deletedAt": null,
            },
        })
    }

    fn history_truncated(self) -> Value {
        let Self {
            thread, thread_id, ..
        } = self;
        let id = format!("{IMPORT_EVENT_PREFIX}:history-truncated:{thread_id}");
        let omitted = thread.omitted_message_count;
        let messages = if omitted == 1 {
            "message was"
        } else {
            "messages were"
        };
        let at = &thread.created_at;
        json!({
            "id": id,
            "type": "turn-item.updated",
            "threadId": thread_id,
            "occurredAt": at,
            "payload": {
                "id": id,
                "threadId": thread_id,
                "runId": null,
                "nodeId": null,
                "providerThreadId": null,
                "providerTurnId": null,
                "nativeItemRef": null,
                "parentItemId": null,
                "ordinal": 0,
                "status": "completed",
                "title": null,
                "startedAt": at,
                "completedAt": at,
                "updatedAt": at,
                "type": "system_notice",
                "message": format!("{omitted} earlier {messages} not imported. This thread keeps the first user message and the most recent history. The original session transcript is unchanged."),
            },
        })
    }

    fn provider_thread(self) -> Value {
        let Self {
            thread,
            provider_thread_id,
            ..
        } = self;
        json!({
            "id": format!("{IMPORT_EVENT_PREFIX}:provider-thread:{provider_thread_id}"),
            "type": "provider-thread.updated",
            "threadId": self.thread_id,
            "driver": thread.source,
            "providerInstanceId": thread.provider_instance_id,
            "occurredAt": thread.updated_at,
            "payload": {
                "id": provider_thread_id,
                "driver": thread.source,
                "providerInstanceId": thread.provider_instance_id,
                "providerSessionId": null,
                "appThreadId": self.thread_id,
                "ownerNodeId": null,
                "nativeThreadRef": {
                    "driver": thread.source,
                    "nativeId": self.native_thread_id,
                    "strength": "strong",
                },
                "nativeConversationHeadRef": null,
                "status": "idle",
                "firstRunOrdinal": null,
                "lastRunOrdinal": null,
                "handoffIds": [],
                "forkedFrom": null,
                "pendingBackgroundTasks": [],
                "createdAt": thread.created_at,
                "updatedAt": thread.updated_at,
            },
        })
    }
}
