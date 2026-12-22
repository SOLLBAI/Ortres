//! The published state of one open thread and the changes to it (`state/threads.ts`).

use super::row::number;
use super::thread_events::{Applied, apply};
use super::thread_history::{HistoryPage, Work, encode_cursor, merge_page};
use super::thread_projection::ThreadProjection;
use super::thread_window::{LIVE_WINDOW_ROWS, Window};
use serde_json::Value;

/// `TEAM_SESSION_THREAD_TAG`
const TEAM_SESSION_THREAD_TAG: &str = "agents-team-session";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThreadStatus {
    /// Nothing loaded yet.
    #[default]
    Empty,
    /// The rows are from before the connection was lost.
    Cached,
    Synchronizing,
    Live,
    /// Deleted, or not on this server.
    Deleted,
}

/// `ThreadHistoryMeta`: what of the timeline is still on the server only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryMeta {
    pub(super) cursor: Option<String>,
    pub has_more: bool,
    pub loading: bool,
    pub error: Option<String>,
    /// The reader loaded older rows, so live updates no longer drop the oldest ones.
    pub expanded: bool,
    pub(super) latest_local_turn_ordinal: Option<i64>,
}

impl HistoryMeta {
    /// A server without paging sends none of these fields, and then there is no more history.
    fn of(snapshot: &Value) -> Self {
        Self {
            cursor: snapshot
                .get("historyCursor")
                .and_then(Value::as_str)
                .map(str::to_owned),
            has_more: snapshot.get("hasMoreHistory") == Some(&Value::Bool(true)),
            latest_local_turn_ordinal: snapshot
                .get("latestLocalTurnOrdinal")
                .filter(|ordinal| ordinal.is_number())
                .map(number),
            ..Self::default()
        }
    }
}

/// Cloning copies pointers and small strings only.
#[derive(Clone, Debug, Default)]
pub struct ThreadState {
    pub projection: Option<ThreadProjection>,
    pub status: ThreadStatus,
    pub error: Option<String>,
    pub history: HistoryMeta,
}

pub(super) enum EventResult {
    Applied,
    Unchanged,
    Deleted,
    NeedsSnapshot,
}

impl ThreadState {
    pub(super) fn status_without_live_data(&self) -> ThreadStatus {
        match (self.status, &self.projection) {
            (ThreadStatus::Deleted, _) => ThreadStatus::Deleted,
            (_, Some(_)) => ThreadStatus::Cached,
            (_, None) => ThreadStatus::Empty,
        }
    }

    pub(super) fn deleted() -> Self {
        Self {
            status: ThreadStatus::Deleted,
            ..Self::default()
        }
    }

    /// `setThread` for a snapshot. Returns its sequence, or `None` when it is unreadable.
    pub(super) fn install(&mut self, mut snapshot: Value, waiting: bool) -> Option<i64> {
        let sequence = snapshot.get("snapshotSequence").map(number)?;
        self.projection = Some(ThreadProjection::from_snapshot(&mut snapshot)?);
        self.history = HistoryMeta::of(&snapshot);
        self.status = if self.error.is_some() {
            ThreadStatus::Cached
        } else {
            status_when(waiting)
        };
        Some(sequence)
    }

    /// `applyEvent`
    pub(super) fn apply_event(
        &mut self,
        sequence: i64,
        event: &mut Value,
        waiting: bool,
    ) -> EventResult {
        if self.status == ThreadStatus::Deleted {
            return EventResult::Unchanged;
        }
        let kind = event.get("type").and_then(Value::as_str);
        if kind == Some("thread.deleted") {
            return EventResult::Deleted;
        }
        let Some(projection) = &self.projection else {
            return EventResult::Unchanged;
        };
        let item_ordinal = (kind == Some("turn-item.updated"))
            .then(|| event.get("payload")?.get("ordinal").map(number))
            .flatten();
        let partial = self.history.has_more || self.history.cursor.is_some();
        // A team session can start complete and outgrow the live window while its member runs.
        let is_team_session = || {
            projection
                .thread
                .get("tags")
                .and_then(Value::as_array)
                .is_some_and(|tags| tags.iter().any(|tag| tag == TEAM_SESSION_THREAD_TAG))
        };
        let trim = !self.history.expanded && (partial || is_team_session());
        let window = Window {
            partial,
            latest_local_turn_ordinal: self.history.latest_local_turn_ordinal,
            trim,
        };
        let next = match apply(projection, event, window) {
            Applied::Unchanged => return EventResult::Unchanged,
            Applied::NeedsSnapshot => return EventResult::NeedsSnapshot,
            Applied::Changed(next) => next,
        };
        if partial {
            self.history.latest_local_turn_ordinal =
                self.history.latest_local_turn_ordinal.max(item_ordinal);
        }
        let before = &projection.visible_turn_items;
        let after = &next.visible_turn_items;
        // Rows fell off the front, so the cursor moves to the new oldest one: paging back then
        // fetches them instead of leaving a gap.
        if trim
            && after.len() == LIVE_WINDOW_ROWS
            && before.len() >= LIVE_WINDOW_ROWS
            && let (Some(oldest), Some(previous)) = (after.first(), before.first())
            && (&oldest.source_thread_id, &oldest.source_item_id)
                != (&previous.source_thread_id, &previous.source_item_id)
        {
            self.history.cursor = Some(encode_cursor(sequence, oldest));
            self.history.has_more = true;
        }
        self.projection = Some(next);
        self.status = status_when(waiting);
        self.error = None;
        EventResult::Applied
    }

    /// The cursor `loadEarlier` pages from: of the timeline, or of one row's collapsed work.
    pub(super) fn page_cursor(&self, work_anchor: Option<&str>) -> Option<String> {
        let Some(anchor) = work_anchor else {
            return self.history.cursor.clone();
        };
        self.projection
            .as_ref()?
            .visible_turn_items
            .iter()
            .find(|row| &*row.source_item_id == anchor)?
            .item
            .get("deferredWork")?
            .get("cursor")?
            .as_str()
            .map(str::to_owned)
    }

    /// Merges one page. `complete` pages move the timeline's cursor; a conversation-only page
    /// comes before the full page of the same range.
    pub(super) fn merge_page(
        &mut self,
        page: &HistoryPage,
        work_anchor: Option<&str>,
        complete: bool,
        keep_paging: bool,
    ) {
        if let Some(projection) = self.projection.as_mut() {
            let work = work_anchor.map(|anchor_id| Work {
                anchor_id,
                next_cursor: page.next_cursor.as_deref(),
            });
            merge_page(projection, page, work);
        }
        self.history.expanded = true;
        if work_anchor.is_none() && complete {
            self.history.cursor.clone_from(&page.next_cursor);
            self.history.has_more = page.has_more;
            self.history.loading = keep_paging;
            self.history.error = None;
        }
    }
}

fn status_when(waiting: bool) -> ThreadStatus {
    if waiting {
        ThreadStatus::Synchronizing
    } else {
        ThreadStatus::Live
    }
}
