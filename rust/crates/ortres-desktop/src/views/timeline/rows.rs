//! What the timeline draws, row by row. Rebuilt only for the items that changed, so heights
//! measured for the others stay valid.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use ortres_client::store::{Row, Rows as Table, ThreadProjection, VisibleRow};
use ortres_client::timeline::{
    Activity, Entry, EntryState, Fold, FoldLabel, ToolCallVisibility, entry_states,
};
use serde_json::Value;

use super::labels::{self, Line};
use super::markdown::{split, with_line_breaks};
use crate::i18n::{I18n, msg};
use crate::views::clock::duration;

const ESTIMATED_MESSAGE_HEIGHT: f32 = 90.0;
const ESTIMATED_LINE_HEIGHT: f32 = 24.0;

/// Names a row across rebuilds: the timeline item and which part of it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RowKey {
    pub item: Arc<str>,
    pub part: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RowKind {
    User {
        /// The text with its line breaks kept, when that differs from the item's own.
        text: Option<Arc<str>>,
        /// Who sent it, when not the person at the keyboard.
        author: Option<String>,
    },
    Assistant {
        /// What the agent sent with a tool, when the item is not a message.
        text: Option<Arc<str>>,
    },
    Line(Line),
    /// Work the server left out of the page; a click loads it.
    MoreWork {
        count: u64,
    },
    /// Stands for work out of view; a click opens it.
    Fold {
        fold: Fold,
        label: String,
    },
}

#[derive(Clone, Debug)]
pub struct TimelineRow {
    pub key: RowKey,
    pub item: Row,
    pub kind: RowKind,
    /// The part of the message text this row shows.
    pub range: Range<usize>,
    pub first: bool,
    pub last: bool,
    /// When the message was sent or finished, on its last row.
    pub time: Option<i64>,
    pub height: f32,
    /// `height` is an estimate until this is set.
    pub measured: bool,
    /// How wide a user message is on its own, which places it at the right edge.
    pub bubble: Option<f32>,
}

impl TimelineRow {
    pub fn text(&self) -> &str {
        let text = match &self.kind {
            RowKind::User {
                text: Some(text), ..
            }
            | RowKind::Assistant { text: Some(text) } => text,
            _ => self.item.str("text").unwrap_or_default(),
        };
        text.get(self.range.clone()).unwrap_or_default()
    }

    /// Whether both draw the same, so a height measured for one holds for the other.
    fn looks_like(&self, other: &Self) -> bool {
        self.key == other.key
            && self.kind == other.kind
            && (self.first, self.last, self.time) == (other.first, other.last, other.time)
            && self.text() == other.text()
            && self.item.get("attachments") == other.item.get("attachments")
    }
}

/// What the rows were made from.
#[derive(Default)]
struct Source {
    items: Arc<Vec<VisibleRow>>,
    /// The other parts of the thread that decide what shows.
    parts: [Table; 5],
    thread: Option<Row>,
    visibility: ToolCallVisibility,
    language: String,
}

impl Source {
    fn of(projection: &ThreadProjection, visibility: ToolCallVisibility, i18n: &I18n) -> Self {
        Self {
            items: Arc::clone(&projection.visible_turn_items),
            parts: [
                &projection.runs,
                &projection.attempts,
                &projection.nodes,
                &projection.provider_turns,
                &projection.runtime_requests,
            ]
            .map(Arc::clone),
            thread: Some(projection.thread.clone()),
            visibility,
            language: i18n.locale().to_owned(),
        }
    }

    fn is(
        &self,
        projection: &ThreadProjection,
        visibility: ToolCallVisibility,
        i18n: &I18n,
    ) -> bool {
        let parts = [
            &projection.runs,
            &projection.attempts,
            &projection.nodes,
            &projection.provider_turns,
            &projection.runtime_requests,
        ];
        Arc::ptr_eq(&self.items, &projection.visible_turn_items)
            && self
                .parts
                .iter()
                .zip(parts)
                .all(|(held, next)| Arc::ptr_eq(held, next))
            && self
                .thread
                .as_ref()
                .is_some_and(|held| held.is(&projection.thread))
            && self.visibility == visibility
            && self.language == i18n.locale()
    }
}

#[derive(Default)]
pub struct Rows {
    source: Source,
    entries: Vec<Entry>,
    states: Vec<EntryState>,
    pub items: Vec<TimelineRow>,
    /// The end in `items` of each source row; hidden ones have no rows.
    ends: Vec<usize>,
    /// The folds the reader opened.
    expanded: HashSet<String>,
    activity: Activity,
    stale: bool,
}

impl Rows {
    /// Opens with these folds open.
    pub fn with_expanded(expanded: HashSet<String>) -> Self {
        Self {
            expanded,
            ..Self::default()
        }
    }

    pub fn expanded(&self) -> &HashSet<String> {
        &self.expanded
    }

    pub fn is_working(&self) -> bool {
        self.activity.working
    }

    pub fn toggle(&mut self, fold: &str) {
        if !self.expanded.remove(fold) {
            self.expanded.insert(fold.to_owned());
        }
        self.stale = true;
    }

    /// A run the reader stops stays open; the next one closes it.
    fn follow_activity(&mut self, next: Activity) {
        if let (Some((run, status)), Some((next_run, next_status))) =
            (&self.activity.run, &next.run)
        {
            if run != next_run {
                self.expanded.remove(run);
            } else if status == "running" && next_status == "interrupted" {
                self.expanded.insert(run.clone());
            }
        }
        self.activity = next;
    }

    fn span(&self, index: usize) -> Range<usize> {
        let start = index.checked_sub(1).map_or(0, |before| self.ends[before]);
        start..self.ends[index]
    }

    /// Follows the thread. Returns whether anything changed.
    pub fn sync(
        &mut self,
        projection: &ThreadProjection,
        visibility: ToolCallVisibility,
        i18n: &I18n,
    ) -> bool {
        if !self.stale && self.source.is(projection, visibility, i18n) {
            return false;
        }
        self.stale = false;
        self.follow_activity(Activity::read(projection));
        let previous =
            std::mem::replace(&mut self.source, Source::of(projection, visibility, i18n));
        let next = &projection.visible_turn_items;
        let same_language = previous.language == self.source.language;
        let previous = previous.items;
        let is_same = |before: &VisibleRow, after: &VisibleRow| {
            before.item.is(&after.item) && before.source_item_id == after.source_item_id
        };
        let kept_entries = previous
            .iter()
            .zip(next.iter())
            .take_while(|(before, after)| is_same(before, after))
            .count();
        let mut held_at: HashMap<&str, usize> = (kept_entries..previous.len())
            .map(|index| (&*previous[index].source_item_id, index))
            .collect();
        let mut old_entries: Vec<Option<Entry>> = self
            .entries
            .split_off(kept_entries)
            .into_iter()
            .map(Some)
            .collect();
        // Where each row was, when it is still the same item.
        let mut origins: Vec<Option<(usize, bool)>> =
            (0..kept_entries).map(|index| Some((index, true))).collect();
        for row in &next[kept_entries..] {
            let origin = held_at
                .remove(&*row.source_item_id)
                .map(|index| (index, is_same(&previous[index], row)));
            let entry = origin
                .filter(|(_, is_same)| *is_same)
                .and_then(|(index, _)| old_entries[index - kept_entries].take());
            self.entries.push(entry.unwrap_or_else(|| Entry::read(row)));
            origins.push(origin);
        }
        let states = entry_states(&self.entries, projection, visibility, &self.expanded);
        let old_states = std::mem::replace(&mut self.states, states);

        let kept = if same_language {
            (0..kept_entries)
                .take_while(|index| old_states[*index] == self.states[*index])
                .count()
        } else {
            0
        };
        let kept_rows = kept.checked_sub(1).map_or(0, |last| self.ends[last]);
        let spans: Vec<Range<usize>> = (kept..previous.len())
            .map(|index| {
                let span = self.span(index);
                span.start - kept_rows..span.end - kept_rows
            })
            .collect();
        let mut tail: Vec<Option<TimelineRow>> = self
            .items
            .split_off(kept_rows)
            .into_iter()
            .map(Some)
            .collect();
        self.ends.truncate(kept);
        for index in kept..next.len() {
            let origin = origins[index];
            let span = origin.map_or(0..0, |(at, _)| spans[at - kept].clone());
            let is_same = same_language
                && origin
                    .is_some_and(|(at, is_same)| is_same && old_states[at] == self.states[index]);
            if is_same {
                self.items
                    .extend(tail[span].iter_mut().filter_map(Option::take));
            } else {
                let start = self.items.len();
                build(
                    &next[index],
                    &self.entries[index],
                    &self.states[index],
                    i18n,
                    &mut self.items,
                );
                for built in &mut self.items[start..] {
                    let held = tail[span.clone()]
                        .iter()
                        .flatten()
                        .find(|held| held.key == built.key);
                    let Some(held) = held else { continue };
                    built.height = held.height;
                    built.measured = held.measured && built.looks_like(held);
                    built.bubble = held.bubble;
                }
            }
            self.ends.push(self.items.len());
        }
        true
    }

    pub fn position(&self, key: &RowKey, near: usize) -> Option<usize> {
        let is_it = |row: &TimelineRow| row.key == *key;
        if self.items.get(near).is_some_and(is_it) {
            return Some(near);
        }
        self.items.iter().position(is_it)
    }
}

fn author(item: &Row, i18n: &I18n) -> Option<String> {
    let has = |key| item.get(key).is_some_and(|value| !value.is_null());
    if has("scheduledTaskId") {
        Some(i18n.t("Automation"))
    } else if has("senderThreadId") || has("linkedSender") {
        Some(i18n.t("Agent"))
    } else {
        None
    }
}

/// A fold's header. Its key names the fold: the row it stands before can change.
fn header(fold: &Fold, item: &Row, i18n: &I18n) -> TimelineRow {
    let timed = |with: &str, without: &str, ms: Option<i64>| match ms {
        Some(ms) => i18n.with(with, &[("duration", &duration(ms, i18n))]),
        None => i18n.t(without),
    };
    let label = match fold.label {
        FoldLabel::Worked(ms) => timed(msg("Worked for {duration}"), msg("Worked"), ms),
        FoldLabel::Stopped(ms) => timed(
            msg("You stopped after {duration}"),
            msg("You stopped this response"),
            ms,
        ),
        FoldLabel::Continued(ms) => timed(msg("Continued for {duration}"), msg("Continued"), ms),
        FoldLabel::Superseded => i18n.t("Superseded attempt"),
    };
    TimelineRow {
        key: RowKey {
            item: format!("fold:{}", fold.key).into(),
            part: 0,
        },
        item: item.clone(),
        kind: RowKind::Fold {
            fold: fold.clone(),
            label,
        },
        range: 0..0,
        first: true,
        last: true,
        time: None,
        height: ESTIMATED_LINE_HEIGHT,
        measured: false,
        bubble: None,
    }
}

fn build(
    row: &VisibleRow,
    entry: &Entry,
    state: &EntryState,
    i18n: &I18n,
    out: &mut Vec<TimelineRow>,
) {
    let item = &row.item;
    let headers = [&state.turn_fold, &state.attempt_fold];
    out.extend(
        headers
            .into_iter()
            .flatten()
            .map(|fold| header(fold, item, i18n)),
    );
    if state.hidden {
        return;
    }
    let start = out.len();
    let mut push = |kind: RowKind, range: Range<usize>, height: f32| {
        out.push(TimelineRow {
            key: RowKey {
                item: Arc::clone(&row.source_item_id),
                part: out.len() - start,
            },
            item: item.clone(),
            kind,
            range,
            first: false,
            last: false,
            time: None,
            height,
            measured: false,
            bubble: None,
        });
    };
    let text = item.str("text").unwrap_or_default();
    match item.str("type") {
        Some("user_message") => {
            let broken: Option<Arc<str>> = with_line_breaks(text).map(Arc::from);
            let author = author(item, i18n);
            for range in split(broken.as_deref().unwrap_or(text)) {
                let kind = RowKind::User {
                    text: broken.clone(),
                    author: author.clone(),
                };
                push(kind, range, ESTIMATED_MESSAGE_HEIGHT);
            }
        }
        Some("assistant_message") => {
            for range in split(text) {
                push(
                    RowKind::Assistant { text: None },
                    range,
                    ESTIMATED_MESSAGE_HEIGHT,
                );
            }
        }
        _ if entry.sent_message().is_some() => {
            let text = entry.sent_message().cloned();
            for range in split(text.as_deref().unwrap_or_default()) {
                let text = text.clone();
                push(RowKind::Assistant { text }, range, ESTIMATED_MESSAGE_HEIGHT);
            }
        }
        _ => {
            let line = RowKind::Line(labels::line(item, i18n));
            push(line, 0..0, ESTIMATED_LINE_HEIGHT);
        }
    }
    let count = item
        .get("deferredWork")
        .and_then(|work| work.get("itemCount"))
        .and_then(Value::as_u64);
    if let Some(count) = count {
        push(RowKind::MoreWork { count }, 0..0, ESTIMATED_LINE_HEIGHT);
    }
    if let Some(first) = out.get_mut(start) {
        first.first = true;
        let mut parts = out[start..].iter_mut().rev();
        if let Some(last) = parts.find(|row| !matches!(row.kind, RowKind::MoreWork { .. })) {
            last.last = true;
            last.time = entry.time_ms().filter(|_| state.has_time);
        }
    }
}
