//! Whether the reader needs the rows that are loaded. While they do not, a long chat keeps its
//! latest turns only (`OpenThread::hold_history`).

use gpui_kit::*;

use super::view::{TimelineView, WorkLoad};

/// What the reader does with the timeline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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
    /// Text in a row is selected, or being selected.
    pub selected: bool,
    /// A fold, a step or a long message that the reader opened.
    pub opened: bool,
    pub rewinding: bool,
    /// Looking through the minimap.
    pub at_minimap: bool,
}

impl Reader {
    pub fn needs_history(self) -> bool {
        self != Self::default()
    }
}

impl TimelineView {
    pub(super) fn reader(&self, cx: &App) -> Reader {
        Reader {
            away: !self.list.is_following_tail(),
            at_start: self.list.logical_scroll_top().item_ix == 0,
            loading: self.loads > 0
                || self.shown.history.loading
                || self.work.values().any(|load| *load == WorkLoad::Loading),
            revealing: self.revealing.is_some(),
            finding: self.finding || self.matched.is_some(),
            selected: self.texts.has_selection(cx),
            opened: self.rows.has_opened() || !self.open_messages.is_empty(),
            rewinding: self.rewinding.is_some(),
            at_minimap: self.minimap.hovered().is_some(),
        }
    }

    /// Takes or gives back the hold on the thread's rows. Called after each draw, which every
    /// change of what the reader does leads to, and before a load.
    pub(super) fn follow_hold(&mut self, cx: &mut Context<Self>) {
        let needs = self.reader(cx).needs_history();
        if needs != self.hold.is_some() {
            self.hold = self
                .thread(cx)
                .filter(|_| needs)
                .map(|thread| thread.hold_history());
        }
    }
}
