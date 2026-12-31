//! The published state of one open thread and the changes to it (`state/threads.ts`).

use super::row::number;
use super::thread_events::{Applied, apply};
use super::thread_history::{HistoryPage, Work, encode_cursor, merge_page};
use super::thread_projection::ThreadProjection;
use super::thread_window::{Window, trim};
use serde_json::Value;
use std::sync::Arc;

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

/// The rows a reader needs, so that they are not dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryReach {
    /// Every loaded row.
    All,
    /// The turn of this item and all after it.
    From(Arc<str>),
}

/// `ThreadHistoryMeta`: what of the timeline is still on the server only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryMeta {
    pub(super) cursor: Option<String>,
    pub has_more: bool,
    pub loading: bool,
    pub error: Option<String>,
    /// What the readers need, one for each; the widest counts.
    pub held: Vec<HistoryReach>,
    /// The server pages history, so a dropped row can be loaded again.
    pub(super) paged: bool,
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
            paged: snapshot
                .get("hasMoreHistory")
                .is_some_and(Value::is_boolean),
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
        let held = std::mem::take(&mut self.history.held);
        self.history = HistoryMeta::of(&snapshot);
        self.history.held = held;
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
        let window = Window {
            partial,
            latest_local_turn_ordinal: self.history.latest_local_turn_ordinal,
        };
        let next = match apply(projection, event, window) {
            Applied::Unchanged => return EventResult::Unchanged,
            Applied::NeedsSnapshot => return EventResult::NeedsSnapshot,
            Applied::Changed(next) => next,
        };
        if partial || self.history.paged {
            self.history.latest_local_turn_ordinal =
                self.history.latest_local_turn_ordinal.max(item_ordinal);
        }
        self.projection = Some(next);
        self.trim_history(sequence);
        self.status = status_when(waiting);
        self.error = None;
        EventResult::Applied
    }

    /// Drops the rows before the live window, unless a reader needs them or the server could
    /// not send them again. `sequence` is that of the last event the rows include. Returns
    /// whether rows were dropped.
    pub(super) fn trim_history(&mut self, sequence: i64) -> bool {
        if !self.history.paged || self.history.held.contains(&HistoryReach::All) {
            return false;
        }
        let Some(projection) = self.projection.as_mut() else {
            return false;
        };
        let partial = self.history.has_more || self.history.cursor.is_some();
        let held = self.history.held.iter();
        let from: Vec<&str> = held
            .filter_map(|reach| match reach {
                HistoryReach::From(item) => Some(&**item),
                HistoryReach::All => None,
            })
            .collect();
        if !trim(projection, partial, &from) {
            return false;
        }
        // The cursor moves to the new oldest row: paging back then fetches the dropped ones
        // instead of leaving a gap. A page on its way no longer fits.
        if let Some(oldest) = projection.visible_turn_items.first() {
            self.history.cursor = Some(encode_cursor(sequence, oldest));
            self.history.has_more = true;
            self.history.loading = false;
            self.history.error = None;
        }
        true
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
