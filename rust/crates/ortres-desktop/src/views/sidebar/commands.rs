//! The thread commands the sidebar sends, shaped as `client-runtime/operations/commands.ts`
//! dispatches them.

use ortres_client::pin_order_key::pin_order_key_between;
use ortres_client::store::Row;
use serde_json::{Value, json};

pub const DISPATCH_METHOD: &str = "orchestration.dispatchCommand";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Pin { order_key: Option<String> },
    Unpin,
    Settle,
    Unsettle,
    Snooze { until: String },
    Unsnooze,
    MarkUnread,
    Delete,
    Archive,
    Rename { title: String },
}

impl Op {
    pub fn payload(&self, command_id: &str, thread_id: &str) -> Value {
        let kind = match self {
            Self::Pin { .. } => "thread.pin",
            Self::Unpin => "thread.unpin",
            Self::Settle => "thread.settle",
            Self::Unsettle => "thread.unsettle",
            Self::Snooze { .. } => "thread.snooze",
            Self::Unsnooze => "thread.unsnooze",
            Self::MarkUnread => "thread.mark-unread",
            Self::Delete => "thread.delete",
            Self::Archive => "thread.archive",
            Self::Rename { .. } => "thread.metadata.update",
        };
        let mut payload = json!({ "type": kind, "commandId": command_id, "threadId": thread_id });
        match self {
            Self::Pin {
                order_key: Some(key),
            } => payload["orderKey"] = key.as_str().into(),
            Self::Rename { title } => payload["title"] = title.as_str().into(),
            Self::Snooze { until } => payload["snoozedUntil"] = until.as_str().into(),
            Self::Unsettle | Self::Unsnooze => payload["reason"] = "user".into(),
            _ => {}
        }
        payload
    }

    pub fn failure(&self) -> &'static str {
        match self {
            Self::Pin { .. } => "Failed to pin thread",
            Self::Unpin => "Failed to unpin thread",
            Self::Settle => "Failed to settle thread",
            Self::Unsettle => "Failed to un-settle thread",
            Self::Snooze { .. } => "Failed to snooze thread",
            Self::Unsnooze => "Failed to wake thread",
            Self::MarkUnread => "Failed to mark thread unread",
            Self::Delete => "Failed to delete thread",
            Self::Archive => "Failed to archive thread",
            Self::Rename { .. } => "Failed to rename thread",
        }
    }
}

/// `topOfPinnedRunOrderKey`: above every pinned thread.
pub fn top_of_pinned_order_key(threads: &[Row]) -> Option<String> {
    let first = threads
        .iter()
        .filter(|thread| thread.str("pinnedAt").is_some())
        .filter_map(|thread| thread.str("pinOrderKey"))
        .min();
    pin_order_key_between(None, first)
}
