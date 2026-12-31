//! Whether the reader needs the rows that are loaded. While they do not, a long chat keeps its
//! latest turns only (`OpenThread::hold_history`).

use std::sync::Arc;

use gpui_kit::*;
use ortres_client::store::HistoryReach;

use super::view::{TimelineView, WorkLoad};

/// What the reader does with the timeline.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Reader {
    /// Not following the end.
    pub away: bool,
    /// The top of the list is on screen, so the oldest rows are.
    pub at_start: bool,
    /// Older rows or left-out work are on their way.
    pub loading: bool,
    /// An item is being scrolled to.
    pub revealing: bool,
    /// The search is open, or shows a match.
    pub finding: bool,
    pub rewinding: bool,
    /// Looking through the minimap.
    pub at_minimap: bool,
    /// The oldest item with selected text, or with a fold, a step or a long message that the
    /// reader opened.
    pub open_from: Option<Arc<str>>,
}

impl Reader {
    /// The rows that must not be dropped.
    pub fn reach(self) -> Option<HistoryReach> {
        let needs_all = self.away
            || self.at_start
            || self.loading
            || self.revealing
            || self.finding
            || self.rewinding
            || self.at_minimap;
        if needs_all {
            Some(HistoryReach::All)
        } else {
            self.open_from.map(HistoryReach::From)
        }
    }
}

impl TimelineView {
    pub(super) fn reader(&self, cx: &App) -> Reader {
        let selected = self.texts.selected(cx);
        let open_from = self.rows.items.iter().find(|row| {
            self.rows.is_opened(row)
                || self.open_messages.contains(&row.key.item)
                || selected.contains(&row.key.item)
        });
        Reader {
            away: !self.list.is_following_tail(),
            at_start: self.list.logical_scroll_top().item_ix == 0,
            loading: self.loads > 0
                || self.shown.history.loading
                || self.work.values().any(|load| *load == WorkLoad::Loading),
            revealing: self.revealing.is_some(),
            finding: self.finding || self.matched.is_some(),
            rewinding: self.rewinding.is_some(),
            at_minimap: self.minimap.hovered().is_some(),
            open_from: open_from.map(|row| row.item.id().into()),
        }
    }

    /// Takes or gives back the hold on the thread's rows. Called after each draw, which every
    /// change of what the reader does leads to, and before a load.
    pub(super) fn follow_hold(&mut self, cx: &mut Context<Self>) {
        let reach = self.reader(cx).reach();
        if reach.as_ref() != self.hold.as_ref().map(|(held, _)| held) {
            // The new hold is taken before the old one goes, so no row goes in between.
            self.hold = reach.and_then(|reach| {
                let thread = self.thread(cx)?;
                Some((reach.clone(), thread.hold_history(reach)))
            });
        }
    }
}
