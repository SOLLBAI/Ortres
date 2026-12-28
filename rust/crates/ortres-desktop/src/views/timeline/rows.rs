//! What the timeline draws, row by row. Rebuilt only for the items that changed, so heights
//! measured for the others stay valid.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use ortres_client::store::{Row, Rows as Table, ThreadProjection, VisibleRow};
use ortres_client::timeline::{
    Activity, Entry, EntryState, Fold, FoldLabel, LiveRow, ToolCallVisibility, entry_states,
    live_row,
};
use serde_json::Value;

use super::labels::{self, Line};
use super::markdown::{split, with_line_breaks};
use super::subagents::{Agent, AgentGroup};
use super::tool_activity::text;
use super::tool_detail;
use super::tool_draw::StepRow;
use super::tool_groups::{Group, Scene, Step, entry_key, exact_plural};
use super::tool_labels::{self, Tool};
use super::turn_changes::{ChangedTurns, TurnChanges};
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
    /// Stands for steps of work that follow each other; a click opens it.
    Group(Group),
    Step(Box<StepRow>),
    /// Stands for subagents that started together; a click opens it.
    Agents(AgentGroup),
    Agent(Box<Agent>),
    /// What the turn above changed; a click shows the diff.
    Changes(TurnChanges),
    /// What the agent does while no step shows it.
    Live(String),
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
    parts: [Table; 8],
    thread: Option<Row>,
    visibility: ToolCallVisibility,
    language: String,
    workspace: Option<String>,
}

impl Source {
    fn of(
        projection: &ThreadProjection,
        visibility: ToolCallVisibility,
        workspace: Option<&str>,
        i18n: &I18n,
    ) -> Self {
        Self {
            items: Arc::clone(&projection.visible_turn_items),
            parts: [
                &projection.runs,
                &projection.attempts,
                &projection.nodes,
                &projection.provider_turns,
                &projection.runtime_requests,
                &projection.subagents,
                &projection.checkpoints,
                &projection.checkpoint_scopes,
            ]
            .map(Arc::clone),
            thread: Some(projection.thread.clone()),
            visibility,
            language: i18n.locale().to_owned(),
            workspace: workspace.map(str::to_owned),
        }
    }

    fn is(
        &self,
        projection: &ThreadProjection,
        visibility: ToolCallVisibility,
        workspace: Option<&str>,
        i18n: &I18n,
    ) -> bool {
        let parts = [
            &projection.runs,
            &projection.attempts,
            &projection.nodes,
            &projection.provider_turns,
            &projection.runtime_requests,
            &projection.subagents,
            &projection.checkpoints,
            &projection.checkpoint_scopes,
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
            && self.workspace.as_deref() == workspace
    }
}

#[derive(Default)]
pub struct Rows {
    source: Source,
    entries: Vec<Entry>,
    /// What each entry says as a step of work, read once.
    tools: Vec<Option<Tool>>,
    states: Vec<EntryState>,
    steps: Vec<Step>,
    /// The turn that ends with each entry, when it changed files.
    changes: Vec<Option<TurnChanges>>,
    changed_turns: ChangedTurns,
    /// The threads the server has, for the titles of those that steps read.
    threads: Option<Table>,
    titles: HashMap<String, String>,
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

    /// Follows the titles of other threads, to be called before [`Self::sync`].
    pub fn follow_threads(&mut self, threads: Option<&Table>) {
        let is_same = match (&self.threads, threads) {
            (Some(held), Some(next)) => Arc::ptr_eq(held, next),
            (held, next) => held.is_none() && next.is_none(),
        };
        if !is_same {
            self.threads = threads.cloned();
            self.stale |= self.read_titles();
        }
    }

    /// `threadReadTargetTitle`. Returns whether a title changed.
    fn read_titles(&mut self) -> bool {
        let tools = self.tools.iter().flatten();
        let read: HashSet<&str> = tools.filter_map(|tool| tool.reads.as_deref()).collect();
        let titles = if read.is_empty() {
            HashMap::new()
        } else {
            let threads = self.threads.iter().flat_map(|threads| threads.iter());
            let is_gone =
                |thread: &Row, key: &str| thread.get(key).is_some_and(|value| !value.is_null());
            threads
                .filter(|thread| read.contains(thread.id()))
                .filter(|thread| !is_gone(thread, "archivedAt") && !is_gone(thread, "deletedAt"))
                .filter_map(|thread| {
                    let title = text(thread.get("title"))?;
                    Some((thread.id().to_owned(), title.to_owned()))
                })
                .collect()
        };
        let changed = titles != self.titles;
        self.titles = titles;
        changed
    }

    /// Follows the thread. Returns whether anything changed.
    pub fn sync(
        &mut self,
        projection: &ThreadProjection,
        visibility: ToolCallVisibility,
        workspace: Option<&str>,
        i18n: &I18n,
    ) -> bool {
        if !self.stale && self.source.is(projection, visibility, workspace, i18n) {
            return false;
        }
        self.stale = false;
        self.follow_activity(Activity::read(projection));
        let source = Source::of(projection, visibility, workspace, i18n);
        let previous = std::mem::replace(&mut self.source, source);
        let next = &projection.visible_turn_items;
        let same_words = previous.language == self.source.language
            && previous.workspace == self.source.workspace;
        let previous = previous.items;
        let is_same = |before: &VisibleRow, after: &VisibleRow| {
            before.item.is(&after.item) && before.source_item_id == after.source_item_id
        };
        let kept_entries = previous
            .iter()
            .zip(next.iter())
            .take_while(|(before, after)| is_same(before, after))
            .count();
        let mut old_tools = self.tools.split_off(kept_entries);
        let read_tool = |row: &VisibleRow, entry: &Entry| {
            let is_message = entry.sent_message().is_some();
            (!is_message).then(|| tool_labels::read(&row.item, workspace, i18n))?
        };
        if !same_words {
            for (index, tool) in self.tools.iter_mut().enumerate() {
                *tool = read_tool(&next[index], &self.entries[index]);
            }
        }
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
            let held = origin
                .filter(|(_, is_same)| *is_same)
                .map(|(index, _)| index - kept_entries);
            let entry = held.and_then(|index| old_entries[index].take());
            let entry = entry.unwrap_or_else(|| Entry::read(row));
            self.tools.push(match held.filter(|_| same_words) {
                Some(index) => old_tools[index].take(),
                None => read_tool(row, &entry),
            });
            self.entries.push(entry);
            origins.push(origin);
        }
        self.read_titles();
        let states = entry_states(&self.entries, projection, visibility, &self.expanded);
        let scene = Scene::new(
            projection,
            &states,
            &self.tools,
            &self.activity,
            &self.expanded,
            &self.titles,
        );
        let steps = scene.steps(i18n);
        self.changed_turns.follow(projection, i18n);
        let changes = self.changed_turns.at_ends(next);
        let old_states = std::mem::replace(&mut self.states, states);
        let old_steps = std::mem::replace(&mut self.steps, steps);
        let old_changes = std::mem::replace(&mut self.changes, changes);
        let shows_alike = |before: usize, after: usize| {
            old_states[before] == self.states[after]
                && old_steps[before] == self.steps[after]
                && old_changes[before] == self.changes[after]
        };

        let kept = if same_words {
            (0..kept_entries)
                .take_while(|index| shows_alike(*index, *index))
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
            let is_same =
                same_words && origin.is_some_and(|(at, is_same)| is_same && shows_alike(at, index));
            if is_same {
                self.items
                    .extend(tail[span].iter_mut().filter_map(Option::take));
            } else {
                let start = self.items.len();
                let shown = Shown {
                    row: &next[index],
                    entry: &self.entries[index],
                    state: &self.states[index],
                    tool: self.tools[index].as_ref(),
                    step: &self.steps[index],
                };
                build(&shown, workspace, i18n, &mut self.items);
                if let Some(changes) = &self.changes[index] {
                    let key = format!("changes:{}", changes.run);
                    let kind = RowKind::Changes(changes.clone());
                    self.items.push(headed(&key, &next[index].item, kind));
                }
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
        self.push_live(projection, i18n);
        true
    }

    /// The row after the last item's; the next sync drops it with what follows the kept rows.
    fn push_live(&mut self, projection: &ThreadProjection, i18n: &I18n) {
        let has_activity = self
            .steps
            .iter()
            .any(|step| step.group.as_ref().is_some_and(|group| group.tail));
        let Some(live) = live_row(&self.entries, projection, has_activity) else {
            return;
        };
        let label = match live {
            LiveRow::Thinking => i18n.t("Thinking"),
            LiveRow::WaitingOnSubagents(count) => {
                let form = msg(
                    "{count, plural, =1 {Waiting on a subagent} other {Waiting on {count} subagents}}",
                );
                exact_plural(form, count as u64, i18n)
            }
        };
        let kind = RowKind::Live(label);
        self.items
            .push(headed("live-activity-row", &projection.thread, kind));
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

/// A header, named by what it opens: the row it stands before can change.
fn headed(key: &str, item: &Row, kind: RowKind) -> TimelineRow {
    TimelineRow {
        key: RowKey {
            item: key.into(),
            part: 0,
        },
        item: item.clone(),
        kind,
        range: 0..0,
        first: true,
        last: true,
        time: None,
        height: ESTIMATED_LINE_HEIGHT,
        measured: false,
        bubble: None,
    }
}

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
    let kind = RowKind::Fold {
        fold: fold.clone(),
        label,
    };
    headed(&format!("fold:{}", fold.key), item, kind)
}

/// One entry and all that decides its rows.
struct Shown<'a> {
    row: &'a VisibleRow,
    entry: &'a Entry,
    state: &'a EntryState,
    tool: Option<&'a Tool>,
    step: &'a Step,
}

impl Shown<'_> {
    fn step_row(&self, tool: &Tool, workspace: Option<&str>, i18n: &I18n) -> StepRow {
        let VisibleRow {
            item,
            source_item_id,
            source_thread_id,
            ..
        } = self.row;
        let expands = tool_detail::has_detail(item, tool);
        let is_open = expands && (self.step.open || self.step.bare);
        let body = is_open.then(|| tool_detail::blocks(item, tool, workspace, i18n).into());
        let fetch = || tool_detail::fetch(source_thread_id, source_item_id, item);
        StepRow {
            key: entry_key(source_item_id),
            icon: tool.icon,
            label: match &self.step.title {
                Some(title) => tool_labels::titled(item, title, i18n),
                None if self.step.alone => tool.alone.clone(),
                None => tool.label.clone(),
            },
            detail: tool.detail.clone(),
            failed: tool.failed,
            nested: tool.groups && !self.step.alone,
            bare: is_open && self.step.bare,
            expands,
            fetch: is_open.then(fetch).flatten(),
            body,
            thread: tool.opens.clone(),
            reads: self.step.title.clone().zip(tool.reads.clone()),
        }
    }
}

fn build(shown: &Shown<'_>, workspace: Option<&str>, i18n: &I18n, out: &mut Vec<TimelineRow>) {
    let Shown {
        row,
        entry,
        state,
        tool,
        step,
    } = *shown;
    let item = &row.item;
    let headers = [&state.turn_fold, &state.attempt_fold];
    out.extend(
        headers
            .into_iter()
            .flatten()
            .map(|fold| header(fold, item, i18n)),
    );
    if let Some(group) = &step.group {
        out.push(headed(&group.key, item, RowKind::Group(group.clone())));
    }
    if let Some(agents) = &step.agents {
        out.push(headed(&agents.key, item, RowKind::Agents(agents.clone())));
    }
    if state.hidden || step.hidden {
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
            let kind = if let Some(agent) = &step.agent {
                RowKind::Agent(Box::new(agent.clone()))
            } else if let Some(tool) = tool {
                RowKind::Step(Box::new(shown.step_row(tool, workspace, i18n)))
            } else {
                RowKind::Line(labels::line(item, i18n))
            };
            push(kind, 0..0, ESTIMATED_LINE_HEIGHT);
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
