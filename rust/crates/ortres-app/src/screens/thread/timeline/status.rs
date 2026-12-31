//! What the timeline says about the connection and the thread instead of messages, or above them.

use ortres_client::connection::ConnectionStatus;
use ortres_client::store::{ThreadState, ThreadStatus};

use super::strings;

/// Why there is nothing to read from, where the user has to do something. A lost connection is
/// not said here: the card on the message box says it.
pub fn unreachable(connection: Option<ConnectionStatus>) -> Option<String> {
    match connection {
        Some(ConnectionStatus::Connected) => None,
        Some(ConnectionStatus::AuthenticationNeeded { reason }) => Some(reason),
        Some(ConnectionStatus::Offline { .. } | ConnectionStatus::Connecting { .. }) => None,
        None | Some(ConnectionStatus::Disconnected) => Some(strings::NOT_CONNECTED.to_owned()),
    }
}

/// What stands in place of the messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Instead {
    Loading,
    Empty,
    Failed(String),
}

/// `None` when there are messages to show.
pub fn instead(state: &ThreadState, rows: usize, unreachable: Option<&str>) -> Option<Instead> {
    if state.status == ThreadStatus::Deleted {
        return Some(Instead::Failed(strings::DELETED.to_owned()));
    }
    if state.projection.is_some() {
        return (rows == 0 && !state.history.has_more).then_some(Instead::Empty);
    }
    let problem = state.error.as_deref().or(unreachable);
    Some(problem.map_or(Instead::Loading, |problem| {
        Instead::Failed(problem.to_owned())
    }))
}

/// `threadSyncLabel`, for messages from before the connection was lost.
pub fn syncing(state: &ThreadState) -> Option<String> {
    let is_behind = matches!(
        state.status,
        ThreadStatus::Cached | ThreadStatus::Synchronizing
    );
    if state.projection.is_none() || !is_behind {
        return None;
    }
    Some(match &state.error {
        Some(error) => format!("{}: {error}", strings::SYNC_FAILED),
        None => strings::SYNCING.to_owned(),
    })
}
