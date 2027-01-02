//! The thread commands the sidebar sends, shaped as `client-runtime/operations/commands.ts`
//! dispatches them.

use ortres_client::pin_order_key::pin_order_key_between;
use ortres_client::store::Row;
use ortres_client::thread_sort::{PinnedReorderAssignment, plan_pinned_reorder};
use serde_json::{Value, json};

use super::model::Section;
use super::strings;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Pin {
        order_key: Option<String>,
    },
    ReorderPin {
        order_key: String,
    },
    ReorderActive {
        order_key: String,
    },
    Unpin,
    Settle,
    Unsettle,
    AutoSettle {
        enabled: bool,
    },
    Snooze {
        until: String,
        indefinite: bool,
    },
    Unsnooze,
    MarkUnread,
    /// The user has seen the thread at this time.
    Visit {
        at: String,
    },
    RegenerateTitle,
    Delete,
    Archive,
    Unarchive,
    Rename {
        title: String,
    },
    SetGroup {
        id: String,
        name: String,
    },
    LeaveGroup,
}

impl Op {
    /// The command without its id.
    pub fn payload(&self, thread_id: &str) -> Value {
        let kind = match self {
            Self::Pin { .. } => "thread.pin",
            Self::ReorderPin { .. } => "thread.pin.reorder",
            Self::ReorderActive { .. } => "thread.active.reorder",
            Self::Unpin => "thread.unpin",
            Self::Settle => "thread.settle",
            Self::Unsettle => "thread.unsettle",
            Self::AutoSettle { .. } => "thread.auto-settle.set",
            Self::Snooze { .. } => "thread.snooze",
            Self::Unsnooze => "thread.unsnooze",
            Self::MarkUnread => "thread.mark-unread",
            Self::Visit { .. } => "thread.visit",
            Self::Delete => "thread.delete",
            Self::Archive => "thread.archive",
            Self::Unarchive => "thread.unarchive",
            Self::Rename { .. } | Self::RegenerateTitle => "thread.metadata.update",
            Self::SetGroup { .. } | Self::LeaveGroup => "thread.group.set",
        };
        let mut payload = json!({ "type": kind, "threadId": thread_id });
        match self {
            Self::Pin {
                order_key: Some(key),
            } => payload["orderKey"] = key.as_str().into(),
            Self::ReorderPin { order_key } | Self::ReorderActive { order_key } => {
                payload["orderKey"] = order_key.as_str().into();
            }
            Self::AutoSettle { enabled } => payload["enabled"] = (*enabled).into(),
            Self::Rename { title } => payload["title"] = title.as_str().into(),
            Self::RegenerateTitle => payload["regenerateTitle"] = true.into(),
            Self::Snooze { until, indefinite } => {
                payload["snoozedUntil"] = until.as_str().into();
                if *indefinite {
                    payload["snoozedIndefinitely"] = true.into();
                }
            }
            Self::Visit { at } => payload["visitedAt"] = at.as_str().into(),
            Self::Unsettle | Self::Unsnooze => payload["reason"] = "user".into(),
            Self::SetGroup { id, name } => {
                payload["group"] = json!({ "id": id, "name": name });
            }
            Self::LeaveGroup => payload["group"] = Value::Null,
            _ => {}
        }
        payload
    }

    pub fn failure(&self) -> &'static str {
        match self {
            Self::Pin { .. } => strings::FAILED_PIN,
            Self::ReorderPin { .. } => strings::FAILED_REORDER_PIN,
            Self::ReorderActive { .. } => strings::FAILED_REORDER_ACTIVE,
            Self::Unpin => strings::FAILED_UNPIN,
            Self::Settle => strings::FAILED_SETTLE,
            Self::Unsettle => strings::FAILED_UNSETTLE,
            Self::AutoSettle { .. } => strings::FAILED_AUTO_SETTLE,
            Self::Snooze { .. } => strings::FAILED_SNOOZE,
            Self::Unsnooze => strings::FAILED_WAKE,
            Self::MarkUnread | Self::Visit { .. } => strings::FAILED_READ_STATE,
            Self::RegenerateTitle => strings::FAILED_REGENERATE,
            Self::Delete => strings::FAILED_DELETE,
            Self::Archive => strings::FAILED_ARCHIVE,
            Self::Unarchive => strings::FAILED_UNDO_ARCHIVE,
            Self::Rename { .. } => strings::FAILED_RENAME,
            Self::SetGroup { .. } | Self::LeaveGroup => strings::FAILED_GROUP,
        }
    }

    /// What takes this change to `thread` back, with the word the notice starts with.
    pub fn undo(&self, thread: &Row) -> Option<(&'static str, Self)> {
        Some(match self {
            Self::Settle => (strings::SETTLED, Self::Unsettle),
            Self::Snooze { .. } => (strings::SNOOZED, Self::Unsnooze),
            Self::Archive => (strings::ARCHIVED, Self::Unarchive),
            Self::Unpin => {
                let order_key = thread.str("pinOrderKey").map(str::to_owned);
                (strings::UNPINNED, Self::Pin { order_key })
            }
            _ => return None,
        })
    }
}

/// Whether rows of `section` can be reordered by dragging. Search results rank by match, and the
/// Active section is time-ordered inside project folders and when the Working shelf is on.
pub fn can_reorder(section: Section, searching: bool, flat: bool, working_shelf: bool) -> bool {
    if searching {
        return false;
    }
    match section {
        Section::Pinned => true,
        Section::Active => flat && !working_shelf,
        Section::Snoozed | Section::Settled => false,
    }
}

/// The order-key writes for dropping `moved_id` onto `over_id` among `ordered_ids`, like the web:
/// the row is removed and put at the target's old index. `keys_by_id` holds every row's stored key.
pub fn plan_reorder(
    ordered_ids: &[String],
    keys_by_id: &[(String, Option<String>)],
    moved_id: &str,
    over_id: &str,
) -> Vec<PinnedReorderAssignment> {
    let Some(from) = ordered_ids.iter().position(|id| id.as_str() == moved_id) else {
        return Vec::new();
    };
    let Some(to) = ordered_ids.iter().position(|id| id.as_str() == over_id) else {
        return Vec::new();
    };
    if from == to {
        return Vec::new();
    }
    let mut order = ordered_ids.to_vec();
    let moved = order.remove(from);
    order.insert(to, moved);
    plan_pinned_reorder(&order, keys_by_id, moved_id)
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
