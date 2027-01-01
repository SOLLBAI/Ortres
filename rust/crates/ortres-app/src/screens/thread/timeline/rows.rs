//! What the timeline draws, row by row. Rebuilt only for the items that changed, and each change
//! is told as [`Edit`]s, so the list keeps the heights and the place of the other rows.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use ortres_client::store::{Row, Rows as Table, ThreadProjection, VisibleRow};
use ortres_client::thread_requests::{PendingApproval, pending_thread_requests};
use ortres_client::timeline::{
    Activity, Entry, EntryState, Fold, FoldLabel, LiveRow, ToolCallVisibility, entry_states,
    live_row, working_row,
};
use ortres_shared::composer_context_references::is_attachment_only_bootstrap_prompt;
use ortres_shared::date_parse::date_parse;
use serde_json::Value;

use super::clock::duration;
use super::lines::{self, Line};
use super::split::{split, with_line_breaks};
use super::tools::activity::text;
use super::tools::detail as tool_detail;
use super::tools::draw::StepRow;
use super::tools::groups::{Group, Scene, Step, entry_key, exact_plural, is_entry_key};
use super::tools::labels::{self as tool_labels, Tool};
use super::tools::subagents::{Agent, AgentGroup};
use super::words::{I18n, msg};
use crate::screens::thread::mcp_view::read::{Page, app_server, page};
use crate::screens::thread::page::ToolDiff;

/// Names a row across rebuilds: the timeline item and which part of it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RowKey {
    pub item: Arc<str>,
    pub part: usize,
}

/// `attribution` of `resolveUserMessagePresentation`
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Author {
    You,
    Ortres,
    Guest(String),
    /// Another agent; with the thread it wrote from.
    Agent(Option<String>),
    Automation,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RowKind {
    User {
        /// The text with its line breaks kept, when that differs from the item's own.
        text: Option<Arc<str>>,
        author: Author,
    },
    Assistant {
        /// What the agent sent with a tool, when the item is not a message.
        text: Option<Arc<str>>,
    },
    Line(Line),
    /// A plan the agent proposes, as a card.
    Plan,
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
    /// A request that waits for the user, with the buttons that answer it.
    Approval(Box<PendingApproval>),
    /// A page the agent rendered.
    Page(Box<Page>),
    /// The app of an MCP server that ran a tool, by the server's name.
    McpApp(String),
    /// How long the agent works on the turn below, from when it started.
    Working(Option<i64>),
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
}

impl TimelineRow {
    pub fn text(&self) -> &str {
        self.whole_text()
            .get(self.range.clone())
            .unwrap_or_default()
    }

    /// Whether this row belongs to the item that the server or a link names.
    pub fn is_entry(&self, name: &str) -> bool {
        *self.key.item == *name
            || self.item.id() == name
            || self.item.str("messageId") == Some(name)
            || self.item.str("planId") == Some(name)
    }

    /// The whole message this row is a part of.
    pub fn whole_text(&self) -> &str {
        match &self.kind {
            RowKind::User {
                text: Some(text), ..
            }
            | RowKind::Assistant { text: Some(text) } => text,
            _ => self.item.str("text").unwrap_or_default(),
        }
    }

    /// A message of the person who reads.
    pub fn is_own(&self) -> bool {
        matches!(
            &self.kind,
            RowKind::User {
                author: Author::You,
                ..
            }
        )
    }

    /// Part of the log of steps (`timelineRowIsWorkLog`).
    pub fn is_work(&self) -> bool {
        matches!(
            self.kind,
            RowKind::Group(_)
                | RowKind::Step(_)
                | RowKind::Agents(_)
                | RowKind::Agent(_)
                | RowKind::Live(_)
                | RowKind::Approval(_)
        )
    }

    /// Says what the agent does now.
    pub fn is_busy(&self) -> bool {
        match &self.kind {
            RowKind::Live(_) => true,
            RowKind::Group(group) => group.tail && !group.failed,
            _ => false,
        }
    }

    /// When the step or turn began.
    pub fn began(&self) -> Option<i64> {
        let time = |key: &str| self.item.str(key).and_then(date_parse);
        time("startedAt").or_else(|| time("updatedAt"))
    }

    /// Whether both draw the same, so a height measured for one holds for the other.
    fn looks_like(&self, other: &Self) -> bool {
        let same = |key: &str| self.item.get(key) == other.item.get(key);
        self.key == other.key
            && self.kind == other.kind
            && (self.first, self.last, self.time) == (other.first, other.last, other.time)
            && self.text() == other.text()
            && same("attachments")
            && same("status")
    }
}

/// What [`Rows::sync`] did to `items`, in order; each counts from the rows as they are then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    /// These rows are gone and this many new ones stand there.
    Replace(Range<usize>, usize),
    /// The same row looks different.
    Change(usize),
}

/// What a click on `row` opens or closes.
fn opens(row: &TimelineRow) -> Option<&str> {
    match &row.kind {
        RowKind::Fold { fold, .. } => Some(&fold.key),
        RowKind::Group(group) => Some(&group.key),
        RowKind::Agents(group) => Some(&group.key),
        RowKind::Step(step) => Some(&step.key),
        _ => None,
    }
}

/// The edits that turn the rows named `old` into `new`, both from `start` on. A row of `new`
/// also says whether it still looks as it did.
fn edits(start: usize, old: &[RowKey], new: &[(&RowKey, bool)]) -> Vec<Edit> {
    let places: HashMap<&RowKey, usize> =
        old.iter().enumerate().map(|(at, key)| (key, at)).collect();
    let mut edits = Vec::new();
    // The first old row not passed yet, and the new rows that wait for a place before it.
    let (mut passed, mut added) = (0, 0);
    let mut place = |at: usize, gone: usize, added: &mut usize| {
        if gone > 0 || *added > 0 {
            let start = start + at - *added;
            edits.push(Edit::Replace(start..start + gone, *added));
            *added = 0;
        }
    };
    let mut changed = Vec::new();
    for (at, (key, same)) in new.iter().enumerate() {
        match places.get(key).filter(|held| **held >= passed) {
            Some(held) => {
                place(at, held - passed, &mut added);
                passed = held + 1;
                if !same {
                    changed.push(Edit::Change(start + at));
                }
            }
            None => added += 1,
        }
    }
    place(new.len(), old.len() - passed, &mut added);
    edits.extend(changed);
    edits
}

/// What the rows were made from.
#[derive(Default)]
struct Source {
    items: Arc<Vec<VisibleRow>>,
    /// The other parts of the thread that decide what shows.
    parts: [Table; 6],
    thread: Option<Row>,
    visibility: ToolCallVisibility,
    workspace: Option<String>,
}

impl Source {
    fn of(
        projection: &ThreadProjection,
        visibility: ToolCallVisibility,
        workspace: Option<&str>,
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
            ]
            .map(Arc::clone),
            thread: Some(projection.thread.clone()),
            visibility,
            workspace: workspace.map(str::to_owned),
        }
    }

    fn is(
        &self,
        projection: &ThreadProjection,
        visibility: ToolCallVisibility,
        workspace: Option<&str>,
    ) -> bool {
        let parts = [
            &projection.runs,
            &projection.attempts,
            &projection.nodes,
            &projection.provider_turns,
            &projection.runtime_requests,
            &projection.subagents,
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
            && self.workspace.as_deref() == workspace
    }
}

/// The thread holds no such item, or not yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotHeld;

#[derive(Default)]
pub struct Rows {
    source: Source,
    entries: Vec<Entry>,
    /// What each entry says as a step of work, read once.
    tools: Vec<Option<Tool>>,
    states: Vec<EntryState>,
    steps: Vec<Step>,
    /// The entry that [`RowKind::Working`] stands before, and since when the agent works.
    working: Option<(usize, Option<i64>)>,
    /// The threads the server has, for the titles of those that steps read.
    threads: Option<Table>,
    titles: HashMap<String, String>,
    pub items: Vec<TimelineRow>,
    /// The end in `items` of each source row; hidden ones have no rows.
    ends: Vec<usize>,
    /// The folds the reader opened.
    expanded: HashSet<String>,
    /// Those of them that the reader opened by hand and still sees.
    opened: HashSet<String>,
    /// The requests that wait, without those `held` while the user types.
    approvals: Vec<PendingApproval>,
    held: HashSet<String>,
    activity: Activity,
    stale: bool,
}

impl Rows {
    pub fn is_working(&self) -> bool {
        self.activity.working
    }

    pub fn toggle(&mut self, fold: &str) {
        if self.expanded.remove(fold) {
            self.opened.remove(fold);
        } else {
            self.expanded.insert(fold.to_owned());
            self.opened.insert(fold.to_owned());
        }
        self.stale = true;
    }

    /// Whether `key` names a step that is closed.
    pub fn opens_step(&self, key: &str) -> bool {
        is_entry_key(key) && !self.expanded.contains(key)
    }

    /// Whether `row` is a fold, a group or a step that the reader opened.
    pub fn is_opened(&self, row: &TimelineRow) -> bool {
        opens(row).is_some_and(|key| self.opened.contains(key))
    }

    /// Forgets what was opened and no row shows any more.
    fn forget_unseen(&mut self) {
        if self.opened.is_empty() {
            return;
        }
        let shown: HashSet<&str> = self.items.iter().filter_map(opens).collect();
        self.opened.retain(|key| shown.contains(key.as_str()));
    }

    /// Leaves these requests as plain steps for now. Returns whether that changed.
    pub fn hold(&mut self, held: &HashSet<String>) -> bool {
        let changed = *held != self.held;
        if changed {
            self.held.clone_from(held);
            self.stale = true;
        }
        changed
    }

    /// A run the reader stops stays open; the next one closes it.
    fn follow_activity(&mut self, next: Activity) {
        if let (Some((run, status)), Some((next_run, next_status))) =
            (&self.activity.run, &next.run)
        {
            if run != next_run {
                self.expanded.remove(run);
                self.opened.remove(run);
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

    /// Follows the thread. Returns what changed, or `None` when nothing was read again.
    pub fn sync(
        &mut self,
        projection: &ThreadProjection,
        visibility: ToolCallVisibility,
        workspace: Option<&str>,
        i18n: &I18n,
    ) -> Option<Vec<Edit>> {
        if !self.stale && self.source.is(projection, visibility, workspace) {
            return None;
        }
        self.stale = false;
        self.follow_activity(Activity::read(projection));
        let mut approvals = pending_thread_requests(projection).approvals;
        approvals.retain(|approval| !self.held.contains(&approval.request_id));
        let old_approvals = std::mem::replace(&mut self.approvals, approvals);
        let source = Source::of(projection, visibility, workspace);
        let previous = std::mem::replace(&mut self.source, source);
        let next = &projection.visible_turn_items;
        let same_words = previous.workspace == self.source.workspace;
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
        let old_states = std::mem::replace(&mut self.states, states);
        let old_steps = std::mem::replace(&mut self.steps, steps);
        let working = working_row(&self.entries, projection);
        let old_working = std::mem::replace(&mut self.working, working);
        let works_before = |working: Option<(usize, Option<i64>)>, at: usize| {
            working.filter(|(before, _)| *before == at)
        };
        let shows_alike = |before: usize, after: usize| {
            old_states[before] == self.states[after]
                && old_steps[before] == self.steps[after]
                && (old_approvals == self.approvals
                    || next[after].item.str("type") != Some("approval_request"))
                && works_before(old_working, before).map(|(_, since)| since)
                    == works_before(self.working, after).map(|(_, since)| since)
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
        let ends_at = spans.last().map_or(0, |span| span.end);
        let old_end: Vec<TimelineRow> = tail[ends_at..].iter().flatten().cloned().collect();
        let old_keys: Vec<RowKey> = tail.iter().flatten().map(|row| row.key.clone()).collect();
        // For each row after the kept ones, whether it looks as before.
        let mut same = Vec::new();
        self.ends.truncate(kept);
        for index in kept..next.len() {
            let origin = origins[index];
            let span = origin.map_or(0..0, |(at, _)| spans[at - kept].clone());
            let is_same =
                same_words && origin.is_some_and(|(at, is_same)| is_same && shows_alike(at, index));
            if is_same {
                self.items
                    .extend(tail[span].iter_mut().filter_map(Option::take));
                same.resize(self.items.len() - kept_rows, true);
            } else {
                let start = self.items.len();
                self.items
                    .extend(working_before(self.working, index, projection));
                let shown = Shown {
                    row: &next[index],
                    entry: &self.entries[index],
                    state: &self.states[index],
                    tool: self.tools[index].as_ref(),
                    step: &self.steps[index],
                };
                build(&shown, workspace, i18n, &self.approvals, &mut self.items);
                same.extend(self.items[start..].iter().map(|built| {
                    let mut held = tail[span.clone()].iter().flatten();
                    held.any(|held| built.looks_like(held))
                }));
            }
            self.ends.push(self.items.len());
        }
        self.items
            .extend(working_before(self.working, next.len(), projection));
        self.push_live(projection, i18n);
        self.push_approvals(projection);
        self.forget_unseen();
        let end = kept_rows + same.len();
        same.extend(self.items[end..].iter().map(|built| {
            let mut held = old_end.iter();
            held.any(|held| built.looks_like(held))
        }));
        let new: Vec<(&RowKey, bool)> = self.items[kept_rows..]
            .iter()
            .map(|row| &row.key)
            .zip(same)
            .collect();
        Some(edits(kept_rows, &old_keys, &new))
    }

    /// Opens what hides the item, to be followed by [`Self::sync`]. Returns the index of its
    /// first row once it shows, and `Err` when the thread does not hold it.
    pub fn open_to(&mut self, item: &str) -> Result<Option<usize>, NotHeld> {
        let held = self.source.items.iter().position(|row| {
            &*row.source_item_id == item
                || row.item.id() == item
                || row.item.str("messageId") == Some(item)
                || row.item.str("planId") == Some(item)
        });
        let Some(index) = held.filter(|index| *index < self.ends.len()) else {
            return Err(NotHeld);
        };
        let state = &self.states[index];
        let step = &self.steps[index];
        if !state.hidden && !step.hidden {
            let id = &self.source.items[index].source_item_id;
            let span = self.span(index);
            let row = self.items[span.clone()]
                .iter()
                .position(|row| row.key.item == *id);
            return Ok(Some(span.start + row.unwrap_or(0)));
        }
        let closed = if state.hidden {
            self.states[..=index].iter().rev().find_map(|state| {
                let folds = [&state.attempt_fold, &state.turn_fold]
                    .into_iter()
                    .flatten();
                let mut closed = folds.filter(|fold| !fold.expanded);
                closed.next().map(|fold| fold.key.to_string())
            })
        } else {
            self.steps[..=index].iter().rev().find_map(|step| {
                let group = step
                    .group
                    .as_ref()
                    .map(|group| (group.expanded, &group.key));
                let agents = step
                    .agents
                    .as_ref()
                    .map(|group| (group.expanded, &group.key));
                let mut closed = group.into_iter().chain(agents).filter(|(open, _)| !open);
                closed.next().map(|(_, key)| key.clone())
            })
        };
        if let Some(key) = closed {
            self.toggle(&key);
        }
        Ok(None)
    }

    /// The requests that no row in view stands for, after all other rows as in the web app.
    fn push_approvals(&mut self, projection: &ThreadProjection) {
        let unmatched: Vec<&PendingApproval> = self
            .approvals
            .iter()
            .filter(|approval| {
                !self.items.iter().any(|row| {
                    matches!(&row.kind, RowKind::Approval(shown) if shown.request_id == approval.request_id)
                })
            })
            .collect();
        for approval in unmatched {
            let key = format!("approval:{}", approval.request_id);
            let kind = RowKind::Approval(Box::new(approval.clone()));
            self.items.push(headed(&key, &projection.thread, kind));
        }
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
}

fn working_before(
    working: Option<(usize, Option<i64>)>,
    entry: usize,
    projection: &ThreadProjection,
) -> Option<TimelineRow> {
    let (_, since) = working.filter(|(at, _)| *at == entry)?;
    let kind = RowKind::Working(since);
    Some(headed("working-indicator-row", &projection.thread, kind))
}

pub(crate) fn author(item: &Row) -> Author {
    let has = |key| item.get(key).is_some_and(|value| !value.is_null());
    let guest = item.get("context").and_then(|context| context.get("guest"));
    if let Some(name) = guest.and_then(|guest| guest.get("name")?.as_str()) {
        Author::Guest(name.to_owned())
    } else if has("scheduledTaskId") {
        Author::Automation
    } else if has("senderThreadId") || has("linkedSender") {
        Author::Agent(item.str("senderThreadId").map(str::to_owned))
    } else if item.str("createdBy") != Some("agent") {
        Author::You
    } else if item.str("creationSource") == Some("server") {
        Author::Ortres
    } else {
        Author::Agent(None)
    }
}

/// What a person reads of a user message: a guest's own words without the note for the agent,
/// and nothing when only files were sent.
fn user_text(item: &Row) -> &str {
    let guest = item.get("context").and_then(|context| context.get("guest"));
    if let Some(text) = guest.and_then(|guest| guest.get("text")?.as_str()) {
        return text;
    }
    let text = item.str("text").unwrap_or_default();
    if is_attachment_only_bootstrap_prompt(text) {
        return "";
    }
    text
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
        let expands = tool_detail::has_detail(item);
        let is_open = expands && (self.step.open || self.step.bare);
        let body = is_open.then(|| tool_detail::blocks(item, tool, workspace, i18n).into());
        let fetch = || tool_detail::fetch(source_thread_id, source_item_id, item);
        StepRow {
            key: entry_key(source_item_id),
            icon: tool.icon,
            label: match &self.step.title {
                // Its words are below.
                _ if is_open && item.str("type") == Some("reasoning") => i18n.t(if tool.active {
                    msg("Thinking")
                } else {
                    msg("Thought")
                }),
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
            diff: (is_open && item.str("type") == Some("file_change")).then(|| ToolDiff {
                thread: source_thread_id.to_string(),
                item: source_item_id.to_string(),
                revision: tool_detail::revision(item),
            }),
            body,
            thread: tool.opens.clone(),
            reads: self.step.title.clone().zip(tool.reads.clone()),
        }
    }
}

/// Sets the row of an app apart from the rows of its tool call.
const APP_PART: usize = usize::MAX;

fn build(
    shown: &Shown<'_>,
    workspace: Option<&str>,
    i18n: &I18n,
    approvals: &[PendingApproval],
    out: &mut Vec<TimelineRow>,
) {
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
    // An app shows whether or not the work around its call does.
    let app = app_server(item).map(|server| TimelineRow {
        key: RowKey {
            item: Arc::clone(&row.source_item_id),
            part: APP_PART,
        },
        item: item.clone(),
        kind: RowKind::McpApp(server.to_owned()),
        range: 0..0,
        first: false,
        last: false,
        time: None,
    });
    if state.hidden || step.hidden {
        out.extend(app);
        return;
    }
    let start = out.len();
    let mut push = |kind: RowKind, range: Range<usize>| {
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
        });
    };
    let text = item.str("text").unwrap_or_default();
    match item.str("type") {
        Some("user_message") => {
            let shown = user_text(item);
            let broken = with_line_breaks(shown).map(Arc::from);
            let own = broken.or_else(|| (shown != text).then(|| shown.into()));
            let range = 0..own.as_deref().unwrap_or(text).len();
            let kind = RowKind::User {
                text: own,
                author: author(item),
            };
            push(kind, range);
        }
        Some("assistant_message") => {
            for range in split(text) {
                push(RowKind::Assistant { text: None }, range);
            }
        }
        Some("proposed_plan") if item.str("markdown").is_some() => push(RowKind::Plan, 0..0),
        _ if entry.is_page() && page(item).is_some() => {
            if let Some(page) = page(item) {
                push(RowKind::Page(Box::new(page)), 0..0);
            }
        }
        _ if entry.sent_message().is_some() => {
            let text = entry.sent_message().cloned();
            for range in split(text.as_deref().unwrap_or_default()) {
                let text = text.clone();
                push(RowKind::Assistant { text }, range);
            }
        }
        _ => {
            let asked = item
                .str("requestId")
                .filter(|_| item.str("type") == Some("approval_request"));
            let asked = approvals
                .iter()
                .find(|approval| asked == Some(&*approval.request_id));
            let kind = if let Some(approval) = asked {
                RowKind::Approval(Box::new(approval.clone()))
            } else if let Some(agent) = &step.agent {
                RowKind::Agent(Box::new(agent.clone()))
            } else if let Some(tool) = tool {
                RowKind::Step(Box::new(shown.step_row(tool, workspace, i18n)))
            } else {
                RowKind::Line(lines::line(item, i18n))
            };
            push(kind, 0..0);
        }
    }
    let count = item
        .get("deferredWork")
        .and_then(|work| work.get("itemCount"))
        .and_then(Value::as_u64);
    if let Some(count) = count {
        push(RowKind::MoreWork { count }, 0..0);
    }
    if let Some(first) = out.get_mut(start) {
        first.first = true;
        let mut parts = out[start..].iter_mut().rev();
        if let Some(last) = parts.find(|row| !matches!(row.kind, RowKind::MoreWork { .. })) {
            last.last = true;
            last.time = entry.time_ms().filter(|_| state.has_time);
        }
    }
    out.extend(app);
}
