//! What the timeline draws, row by row. Rebuilt only for the items that changed, so heights
//! measured for the others stay valid.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use ortres_client::store::{Row, VisibleRow};
use serde_json::Value;

use super::labels::{self, Line};
use super::markdown::{split, with_line_breaks};
use crate::i18n::I18n;

const ESTIMATED_MESSAGE_HEIGHT: f32 = 90.0;
const ESTIMATED_LINE_HEIGHT: f32 = 24.0;
const ANSWER_MESSAGE_PREFIX: &str = "async-answer:";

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
    Assistant,
    Line(Line),
    /// Work the server left out of the page; a click loads it.
    MoreWork {
        count: u64,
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
            } => text,
            _ => self.item.str("text").unwrap_or_default(),
        };
        text.get(self.range.clone()).unwrap_or_default()
    }

    /// Whether both draw the same, so a height measured for one holds for the other.
    fn looks_like(&self, other: &Self) -> bool {
        self.key == other.key
            && self.kind == other.kind
            && (self.first, self.last) == (other.first, other.last)
            && self.text() == other.text()
            && self.item.get("attachments") == other.item.get("attachments")
    }
}

#[derive(Default)]
pub struct Rows {
    source: Arc<Vec<VisibleRow>>,
    pub items: Vec<TimelineRow>,
    /// The end in `items` of each source row; hidden ones have no rows.
    ends: Vec<usize>,
}

impl Rows {
    fn span(&self, index: usize) -> Range<usize> {
        let start = index.checked_sub(1).map_or(0, |before| self.ends[before]);
        start..self.ends[index]
    }

    /// Follows the thread's rows. Returns whether anything changed.
    pub fn sync(&mut self, next: &Arc<Vec<VisibleRow>>, i18n: &I18n) -> bool {
        if Arc::ptr_eq(&self.source, next) {
            return false;
        }
        let previous = std::mem::replace(&mut self.source, Arc::clone(next));
        let same = previous
            .iter()
            .zip(next.iter())
            .take_while(|(before, after)| {
                before.item.is(&after.item) && before.source_item_id == after.source_item_id
            })
            .count();
        let kept = same.checked_sub(1).map_or(0, |last| self.ends[last]);
        let mut held: HashMap<&str, (usize, Range<usize>)> = (same..previous.len())
            .map(|index| {
                let span = self.span(index);
                let span = span.start - kept..span.end - kept;
                (&*previous[index].source_item_id, (index, span))
            })
            .collect();
        let mut tail: Vec<Option<TimelineRow>> =
            self.items.split_off(kept).into_iter().map(Some).collect();
        self.ends.truncate(same);
        for row in &next[same..] {
            let found = held.remove(&*row.source_item_id);
            let is_answer = row
                .item
                .str("messageId")
                .is_some_and(|id| id.starts_with(ANSWER_MESSAGE_PREFIX));
            match found {
                Some((index, span)) if previous[index].item.is(&row.item) && !is_answer => {
                    self.items
                        .extend(tail[span].iter_mut().filter_map(Option::take));
                }
                found => {
                    let start = self.items.len();
                    build(row, next, i18n, &mut self.items);
                    let span = found.map_or(0..0, |(_, span)| span);
                    for (built, held) in self.items[start..].iter_mut().zip(&tail[span]) {
                        let Some(held) = held else { continue };
                        built.height = held.height;
                        built.measured = held.measured && built.looks_like(held);
                        built.bubble = held.bubble;
                    }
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

/// The rows the web app leaves out of its timeline
/// (`deriveTimelineEntriesFromVisibleTurnItems`).
fn is_hidden(item: &Row, all: &[VisibleRow]) -> bool {
    match item.str("type") {
        Some("checkpoint") => true,
        // `turnItemIsWorkspacePreparation`
        Some("command_execution") => {
            item.str("input") == Some("Preparing workspace") && item.get("deferredWork").is_none()
        }
        Some("error") => {
            item.str("status") == Some("cancelled")
                && item.get("deferredWork").is_none()
                && item
                    .get("failure")
                    .is_some_and(|failure| failure["code"] == WORKSPACE_PREPARATION_FAILURE_CODE)
        }
        Some("user_message") => {
            let queued = item.str("inputIntent") == Some("queued_turn")
                && item.str("status") == Some("pending");
            let answered = || {
                let request = item.str("messageId")?.strip_prefix(ANSWER_MESSAGE_PREFIX)?;
                all.iter()
                    .find(|row| {
                        row.item.str("type") == Some("user_input_request")
                            && row.item.get("runId") == item.get("runId")
                            && row
                                .item
                                .get("questionAnswer")
                                .is_some_and(|answer| answer["requestId"] == request)
                    })
                    .map(|_| ())
            };
            queued || answered().is_some()
        }
        _ => false,
    }
}

/// `ORCHESTRATION_V2_WORKSPACE_PREPARATION_FAILURE_CODE`
const WORKSPACE_PREPARATION_FAILURE_CODE: &str = "workspace_preparation_failed";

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

fn build(row: &VisibleRow, all: &[VisibleRow], i18n: &I18n, out: &mut Vec<TimelineRow>) {
    let item = &row.item;
    if is_hidden(item, all) {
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
                push(RowKind::Assistant, range, ESTIMATED_MESSAGE_HEIGHT);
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
        }
    }
}
