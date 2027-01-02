//! The timeline of one thread: follows its state and keeps the list in step with it.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::text::MarkdownExtensions;
use gpui_kit::base::text::{TextViewSelection, TextViewState};
use gpui_kit::*;
use ortres_client::delayed_status::{
    DelayedStatusInput, DelayedStatusState, delayed_status_deadline, shown_delayed_status,
    step_delayed_status,
};
use ortres_client::store::{
    HistoryHold, HistoryReach, HistoryRequest, HistoryResult, OpenThread, Row, Rows as Table,
    ShellSnapshot, ThreadState,
};
use ortres_client::thread_commands::uuid_v4;
use ortres_client::timeline::ToolCallVisibility;
use ortres_shared::assistant_citations::AssistantCitation;
use serde_json::{Value, json};

use super::clock::{Clock, now_ms};
use super::draw::{attached, text};
use super::failure::Recoveries;
use super::images::Images;
use super::rewind::{Restore, Targets};
use super::rows::{Edit, RowKey, RowKind, Rows, TimelineRow};
use super::texts::Texts;
use super::tools::detail::{Fetch, Fetched};
use super::tools::light;
use super::visits::Visits;
use super::words::I18n;
use super::{status, strings};
use crate::live::{self, Live};
use crate::screens::thread::composer::reply;
use crate::screens::thread::composer::state::Composer;
use crate::screens::thread::find::FindMatch;
use crate::screens::thread::find::minimap::Minimap;
use crate::screens::thread::mcp_view::read::Page;
use crate::screens::thread::mcp_view::{cards, strings as mcp_strings};
use crate::screens::thread::page::{PanelTab, ThreadContext, ThreadEvent, ToolDiff};
use crate::screens::thread::panel::browser::open_link;
use crate::screens::thread::requests::ApprovalsShown;
use crate::shell::navigate;
use crate::theme::Theme;
use crate::ui::markdown::{MarkdownLinkKind, MarkdownOptions, markdown_extensions};

/// Rows measured above and below the window, which also bounds how far a page key goes.
const OVERDRAW: Pixels = px(1_000.);
/// The list starts with the way to older turns; the rows follow.
pub(super) const LEAD: usize = 1;
/// Older turns load when this few rows are left above.
const NEAR_START: usize = 3;
/// `SCROLL_TO_END` shows when this much is below the window.
const END_SLACK: Pixels = px(4.);

/// How far the mouse may move between going down and up and still click.
const CLICK_SLACK: f64 = 4.;

/// `TEAM_SESSION_THREAD_TAG`
const TEAM_SESSION_TAG: &str = "agents-team-session";
pub(super) const DISPATCH: &str = "orchestration.dispatchCommand";

/// Work that the reader asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WorkLoad {
    Loading,
    Failed,
}

pub struct TimelineView {
    context: Option<Entity<ThreadContext>>,
    pub(super) _subscriptions: Vec<Subscription>,
    pub(in crate::screens::thread) theme: Rc<Theme>,
    pub(super) focus: FocusHandle,
    /// The keyboard was in the timeline when it was drawn last.
    had_focus: bool,
    pub(in crate::screens::thread) rows: Rows,
    pub(in crate::screens::thread) list: ListState,
    /// Of the list when it was drawn last; the rows cannot ask the list while it draws them.
    pub(super) width: Pixels,
    pub(super) is_narrow: bool,
    pub(super) is_watched: bool,
    pub(super) on_subagent: Option<super::OpenSubagent>,
    pub(super) shown: Arc<ThreadState>,
    visibility: ToolCallVisibility,
    workspace: Option<String>,
    threads: Option<Table>,
    unreachable: Option<String>,
    pub(super) clock: Clock,
    /// The time that recorded messages are read at; else now.
    pub(super) now: Option<i64>,
    pub(super) texts: Texts,
    pub(super) markdown: (MarkdownExtensions, MarkdownOptions),
    pub(super) details: HashMap<Fetch, Fetched>,
    pub(super) work: HashMap<String, WorkLoad>,
    pub(super) images: Images,
    pub(super) visits: Visits,
    pub(super) open_messages: HashSet<Arc<str>>,
    pub(in crate::screens::thread) minimap: Minimap,
    pub(super) matched: Option<FindMatch>,
    /// Counts the search results shown.
    pub(super) mark: u64,
    /// The item to scroll to once it is loaded.
    pub(super) revealing: Option<String>,
    /// The search over the thread is open.
    pub(super) finding: bool,
    /// Loads that were asked for and have not answered.
    pub(super) loads: usize,
    /// Keeps the rows while the reader needs them ([`Self::follow_hold`]).
    pub(super) hold: Option<(HistoryReach, HistoryHold)>,
    pub(super) forking: Option<String>,
    pub(super) targets: Targets,
    /// A copy of [`Composer::is_rewinding`].
    pub(super) rewinding: bool,
    pub(super) restore: Restore,
    pub(super) recoveries: Recoveries,
    pub(super) problem: Option<String>,
    /// Answers the approval rows.
    pub(super) composer: Option<Entity<Composer>>,
    approvals: ApprovalsShown,
    sync_status: Option<DelayedStatusState<String>>,
    sync_wait: Option<Task<()>>,
    /// Moves the time on the row that says how long the agent works.
    timer: Option<Task<()>>,
    /// The light on what the agent does now may move (`tools/light.rs`).
    pub(super) moves: bool,
    /// Draws the next step of that light.
    pub(super) light: Option<Task<()>>,
    /// What the mouse went down on, and where, until it comes up.
    pub(super) pressed: Option<(String, Point<Pixels>)>,
    /// The step that was just opened and not drawn yet.
    just_opened: Option<String>,
    /// The selection that the Quote action would cite.
    pub(super) quote: Option<QuoteSelection>,
}

/// What a quotable response text names.
pub(super) struct QuoteTarget {
    pub message_id: String,
    pub item_id: Arc<str>,
    /// The response text that citation offsets count through.
    pub base: Arc<str>,
    /// Where the rendered text starts in `base`, in bytes.
    pub offset: usize,
}

impl QuoteTarget {
    /// The target of a row that can be quoted, when it has an id to open again.
    pub(super) fn of(row: &TimelineRow, base: Arc<str>, offset: usize) -> Option<Self> {
        let message_id = match &row.kind {
            RowKind::Assistant { .. } => row.item.str("messageId")?,
            RowKind::Plan => row.item.str("planId").unwrap_or(row.item.id()),
            _ => return None,
        };
        if message_id.is_empty() {
            return None;
        }
        Some(Self {
            message_id: message_id.to_owned(),
            item_id: Arc::clone(&row.key.item),
            base,
            offset,
        })
    }
}

/// The selected text and where to offer to quote it.
pub(super) struct QuoteSelection {
    pub position: Point<Pixels>,
    pub citation: AssistantCitation,
    pub state: Entity<TextViewState>,
    pub key: RowKey,
}

fn setting<'a>(cx: &'a App, key: &str) -> &'a str {
    let live = Live::get(cx);
    let value = live.and_then(|live| live.preferences().values().get(key)?.as_str());
    value.unwrap_or_default()
}

/// The folder that paths in the thread are read from.
fn workspace(thread: Option<&Row>, shell: Option<&ShellSnapshot>) -> Option<String> {
    let thread = thread?;
    if let Some(worktree) = thread.str("worktreePath") {
        return Some(worktree.to_owned());
    }
    let project = thread.str("projectId")?;
    let mut projects = shell?.projects.iter();
    let project = projects.find(|row| row.id() == project)?;
    project.str("workspaceRoot").map(str::to_owned)
}

impl TimelineView {
    pub fn for_thread(context: &Entity<ThreadContext>, cx: &mut Context<Self>) -> Self {
        let mut view = Self::empty(cx);
        view._subscriptions = vec![
            cx.observe(context, |this, _, cx| this.follow(cx)),
            cx.subscribe(context, |this, _, event, cx| match event {
                ThreadEvent::Reveal(item) => this.reveal(item.clone(), cx),
                ThreadEvent::Match(found) => this.show_match(found.clone(), cx),
                ThreadEvent::Finding(finding) => {
                    this.finding = *finding;
                    this.follow_hold(cx);
                }
                _ => {}
            }),
        ];
        view.context = Some(context.clone());
        view.follow(cx);
        view
    }

    /// Shows a recorded thread, as it was read at `now`.
    pub fn recorded(state: ThreadState, now: i64, cx: &mut Context<Self>) -> Self {
        let mut view = Self::empty(cx);
        view.now = Some(now);
        view.clock = Clock::utc(true);
        view.show(Arc::new(state), None, cx);
        view
    }

    fn empty(cx: &mut Context<Self>) -> Self {
        let list = ListState::new(LEAD, ListAlignment::Top, OVERDRAW);
        list.set_follow_mode(FollowMode::Tail);
        let view = cx.weak_entity();
        list.set_scroll_handler(move |event, _, cx| {
            // The list is in use while it tells this.
            if event.visible_range.start <= NEAR_START && !event.is_following_tail {
                let view = view.clone();
                cx.defer(move |cx| {
                    let _ = view.update(cx, |this, cx| this.load_earlier_unasked(cx));
                });
            }
        });
        let mut view = Self {
            context: None,
            _subscriptions: Vec::new(),
            theme: Rc::new(Theme::installed(cx).clone()),
            focus: cx.focus_handle(),
            had_focus: false,
            rows: Rows::default(),
            list,
            width: px(0.),
            is_narrow: false,
            is_watched: false,
            on_subagent: None,
            shown: Arc::default(),
            visibility: ToolCallVisibility::default(),
            workspace: None,
            threads: None,
            unreachable: None,
            clock: Clock::new(""),
            now: None,
            texts: Texts::default(),
            markdown: (
                markdown_extensions(MarkdownOptions::default()),
                MarkdownOptions::default(),
            ),
            details: HashMap::new(),
            work: HashMap::new(),
            images: Images::default(),
            open_messages: HashSet::new(),
            minimap: Minimap::default(),
            matched: None,
            mark: 0,
            revealing: None,
            finding: false,
            loads: 0,
            hold: None,
            forking: None,
            problem: None,
            targets: Targets::default(),
            rewinding: false,
            restore: Restore::Nothing,
            recoveries: Recoveries::default(),
            composer: None,
            approvals: ApprovalsShown::default(),
            visits: Visits::default(),
            sync_status: None,
            sync_wait: None,
            timer: None,
            moves: false,
            light: None,
            pressed: None,
            just_opened: None,
            quote: None,
        };
        view.read_links(None, cx);
        view
    }

    /// Lets `composer`, which shows the same thread, answer the approvals.
    pub fn answer_with(&mut self, composer: Entity<Composer>, cx: &mut Context<Self>) {
        self._subscriptions
            .push(cx.observe(&composer, |this, _, cx| this.follow_composer(cx)));
        self.composer = Some(composer);
        self.follow_composer(cx);
    }

    /// The composer changes with each typed letter; the rows care about little of it.
    fn follow_composer(&mut self, cx: &mut Context<Self>) {
        let Some(composer) = self.composer.clone() else {
            return;
        };
        if composer.read(cx).rewind_problem.is_some() {
            self.problem = composer.update(cx, |composer, _| composer.rewind_problem.take());
            cx.notify();
        }
        let rewinding = composer.read(cx).is_rewinding();
        if rewinding != self.rewinding {
            self.rewinding = rewinding;
            cx.notify();
        }
        let shown = composer.read(cx).approvals_shown(cx);
        if shown == self.approvals {
            return;
        }
        if self.rows.hold(&shown.held) {
            self.sync(cx);
        }
        self.approvals = shown;
        cx.notify();
    }

    /// Links in messages are read from the workspace.
    fn read_links(&mut self, thread_id: Option<String>, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        let options = MarkdownOptions {
            cwd: self.workspace.clone(),
            thread_id,
            on_link_click: Some(Arc::new(move |link, _, cx| {
                let _ = view.update(cx, |this, cx| this.open_link(link, cx));
            })),
            ..MarkdownOptions::default()
        };
        self.markdown = (markdown_extensions(options.clone()), options);
    }

    pub(super) fn thread(&self, cx: &App) -> Option<OpenThread> {
        self.context.as_ref()?.read(cx).timeline().cloned()
    }

    /// Reads the thread and the settings after either changed.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let state = self.thread(cx).map(|thread| thread.state());
        let live = Live::get(cx);
        let unreachable = status::unreachable(live.and_then(Live::connection));
        let shell = live.and_then(Live::shell);
        let clock = Clock::new(setting(cx, "timestampFormat"));
        if (&unreachable, clock) != (&self.unreachable, self.clock) {
            self.unreachable = unreachable;
            self.clock = clock;
            cx.notify();
        }
        self.visibility = ToolCallVisibility::from_setting(setting(cx, "toolCallVisibility"));
        let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
        let state = state.unwrap_or_else(|| Arc::clone(&self.shown));
        self.show(state, snapshot, cx);
        self.visit(cx);
    }

    #[cfg(test)]
    pub(in crate::screens::thread) fn show_recorded(
        &mut self,
        state: Arc<ThreadState>,
        cx: &mut Context<Self>,
    ) {
        self.show(state, None, cx);
    }

    pub(super) fn show(
        &mut self,
        state: Arc<ThreadState>,
        shell: Option<&ShellSnapshot>,
        cx: &mut Context<Self>,
    ) {
        let thread = state.projection.as_ref().map(|shown| &shown.thread);
        let workspace = workspace(thread, shell);
        let id = thread.and_then(|thread| thread.str("id"));
        if workspace != self.workspace || id != self.markdown.1.thread_id.as_deref() {
            self.workspace = workspace;
            self.read_links(id.map(str::to_owned), cx);
        }
        self.threads = shell.map(|shell| Arc::clone(&shell.threads));
        if !Arc::ptr_eq(&state, &self.shown) {
            self.shown = state;
            cx.notify();
        }
        self.follow_sync(false, cx);
        self.sync(cx);
        if self.targets.follow(&self.shown) {
            cx.notify();
        }
        if self.rewinding
            && let Some(composer) = self.composer.clone()
        {
            let state = Arc::clone(&self.shown);
            composer.update(cx, |composer, cx| composer.follow_rewind(&state, cx));
        }
        self.follow_timer(cx);
        if self.revealing.is_some() {
            self.try_reveal(cx);
        }
    }

    fn follow_timer(&mut self, cx: &mut Context<Self>) {
        if !self.rows.is_working() || self.now.is_some() {
            self.timer = None;
        } else if self.timer.is_none() {
            self.timer = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    let ticked = this.update(cx, |this, cx| {
                        let shown = this.rows.items.get(this.visible_rows()).unwrap_or_default();
                        if shown
                            .iter()
                            .any(|row| matches!(row.kind, RowKind::Working(Some(_))))
                        {
                            cx.notify();
                        }
                    });
                    if ticked.is_err() {
                        return;
                    }
                }
            }));
        }
    }

    /// Moves the light on while a line that has it is on screen. Called after each draw, so it
    /// ends by itself once the page or the window is no longer drawn.
    pub(super) fn follow_light(&mut self, cx: &mut Context<Self>) {
        if !self.moves || self.light.is_some() {
            return;
        }
        let shown = self.rows.items.get(self.visible_rows()).unwrap_or_default();
        if shown.iter().any(TimelineRow::is_busy) {
            self.light = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(light::STEP).await;
                let _ = this.update(cx, |this, cx| {
                    this.light = None;
                    cx.notify();
                });
            }));
        }
    }

    /// Brings the rows and the list in step with the thread.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let state = Arc::clone(&self.shown);
        let Some(projection) = &state.projection else {
            return;
        };
        let top = self.list.logical_scroll_top();
        let anchor = (!self.list.is_following_tail())
            .then(|| self.rows.items.get(top.item_ix.saturating_sub(LEAD)))
            .flatten()
            .map(|row| row.key.clone());
        self.rows.follow_threads(self.threads.as_ref());
        let workspace = self.workspace.as_deref();
        let edits = self
            .rows
            .sync(projection, self.visibility, workspace, &I18n);
        let Some(edits) = edits else { return };
        let is_gone = |edit: &Edit| matches!(edit, Edit::Replace(range, _) if !range.is_empty());
        if edits.iter().any(is_gone) {
            self.forget_gone(cx);
        }
        for edit in edits {
            match edit {
                Edit::Replace(range, count) => {
                    // The way to older turns stays in place, not what the reader sees below it.
                    let top = self.list.logical_scroll_top();
                    let is_before = range.start == 0 && self.list.item_count() > LEAD;
                    if is_before && top.item_ix < LEAD && !self.list.is_following_tail() {
                        self.list.scroll_to(ListOffset {
                            item_ix: LEAD,
                            offset_in_item: px(0.),
                        });
                    }
                    self.list
                        .splice(range.start + LEAD..range.end + LEAD, count);
                }
                Edit::Change(at) => self.list.remeasure_items(at + LEAD..at + LEAD + 1),
            }
        }
        if let Some(anchor) = anchor {
            let current = self.list.logical_scroll_top().item_ix.checked_sub(LEAD);
            if current
                .and_then(|at| self.rows.items.get(at))
                .map(|row| &row.key)
                != Some(&anchor)
                && let Some(at) = self.rows.items.iter().position(|row| row.key == anchor)
            {
                // A history page can replace the first visible work group while adding rows above it.
                self.list.scroll_to(ListOffset {
                    item_ix: at + LEAD,
                    offset_in_item: if top.item_ix < LEAD {
                        px(0.)
                    } else {
                        top.offset_in_item
                    },
                });
            }
        }
        self.follow_minimap();
        cx.notify();
    }

    /// Drops what is kept for items whose rows are no longer loaded.
    fn forget_gone(&mut self, cx: &mut Context<Self>) {
        let Some(projection) = &self.shown.projection else {
            return;
        };
        let loaded = || projection.visible_turn_items.iter();
        let mut items: HashSet<&str> = loaded().map(|row| &*row.source_item_id).collect();
        // The rows that stand for no item, as a request that waits.
        items.extend(self.rows.items.iter().map(|row| &*row.key.item));
        self.details.retain(|fetch, _| items.contains(&*fetch.item));
        self.work.retain(|item, _| items.contains(item.as_str()));
        self.open_messages.retain(|item| items.contains(&**item));
        self.texts.retain(&items);
        let files: HashSet<&str> = loaded()
            .flat_map(|row| attached(&row.item))
            .map(|file| text(file, "id"))
            .collect();
        self.images.retain(&files, cx);
    }

    pub(in crate::screens::thread) fn follow_minimap(&mut self) {
        let thread = self.shown.projection.as_ref().map(|shown| &shown.thread);
        let tags = thread.and_then(|thread| thread.get("tags")?.as_array());
        let is_team = tags.is_some_and(|tags| tags.iter().any(|tag| tag == TEAM_SESSION_TAG));
        self.minimap.follow(&self.rows.items, is_team);
    }

    pub(in crate::screens::thread) fn has_older_turns(&self) -> bool {
        self.shown.history.has_more
    }

    /// Shows that messages are behind only when it takes a while.
    fn follow_sync(&mut self, deadline_passed: bool, cx: &mut Context<Self>) {
        let value = status::syncing(&self.shown);
        let wants_change = value.as_ref() != self.syncing();
        let input = DelayedStatusInput {
            key: String::new(),
            value,
            deadline_passed,
            show_delay_ms: None,
        };
        let next = step_delayed_status(self.sync_status.as_ref(), input, now_ms);
        if self.sync_status.as_ref() == Some(&next) && self.sync_wait.is_some() {
            return;
        }
        let deadline = delayed_status_deadline(&next).filter(|_| wants_change);
        self.sync_wait = deadline.map(|at| {
            let wait = Duration::from_millis(at.saturating_sub(now_ms()).max(0) as u64);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |this, cx| {
                    this.sync_wait = None;
                    this.follow_sync(true, cx);
                });
            })
        });
        if self.sync_status.as_ref() != Some(&next) {
            self.sync_status = Some(next);
            cx.notify();
        }
    }

    pub(super) fn syncing(&self) -> Option<&String> {
        shown_delayed_status(self.sync_status.as_ref()?, "")
    }

    pub(super) fn instead(&self) -> Option<status::Instead> {
        let rows = self.rows.items.len();
        status::instead(&self.shown, rows, self.unreachable.as_deref())
    }

    pub(super) fn now(&self) -> i64 {
        self.now.unwrap_or_else(now_ms)
    }

    pub(super) fn thread_title(&self, id: &str) -> Option<&str> {
        let mut threads = self.threads.iter().flat_map(|threads| threads.iter());
        threads.find(|thread| thread.id() == id)?.str("title")
    }

    /// Opens or closes a fold, a group or the details of a step.
    pub(super) fn toggle(&mut self, key: &str, cx: &mut Context<Self>) {
        // An opened step is being read, so new ones must not push it away.
        let opens_step = self.rows.opens_step(key);
        if opens_step || !self.rows.is_working() {
            self.list.pause_following_tail();
        }
        self.just_opened = opens_step.then(|| key.to_owned());
        self.rows.toggle(key);
        self.sync(cx);
    }

    /// The button came up at `at`. A click that the line itself got has taken the press already.
    pub(super) fn release(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        let Some((key, from)) = self.pressed.take() else {
            return;
        };
        if (at - from).magnitude() <= CLICK_SLACK {
            self.toggle(&key, cx);
        }
    }

    /// Scrolls to what a step opened below the window, as far as its own line stays in view.
    pub(super) fn show_opened(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.just_opened.take() else {
            return;
        };
        let is_it = |row: &TimelineRow| matches!(&row.kind, RowKind::Step(step) if step.key == key);
        let at = self.rows.items.iter().position(is_it);
        let Some(bounds) = at.and_then(|at| self.list.bounds_for_item(at + LEAD)) else {
            return;
        };
        let window = self.list.viewport_bounds();
        let hidden = bounds.bottom() - window.bottom();
        let room = bounds.top() - window.top();
        if hidden > px(0.) && room > px(0.) {
            self.list.scroll_by(hidden.min(room));
            cx.notify();
        }
    }

    pub(super) fn is_away_from_end(&self) -> bool {
        let below =
            self.list.max_offset_for_scrollbar().y + self.list.scroll_px_offset_for_scrollbar().y;
        !self.list.is_following_tail() && below > END_SLACK
    }

    pub(super) fn scroll_to_end(&mut self, cx: &mut Context<Self>) {
        self.list.set_follow_mode(FollowMode::Tail);
        cx.notify();
    }

    /// Brings a row to the top of the window.
    pub(in crate::screens::thread) fn scroll_to_row(&mut self, at: usize, cx: &mut Context<Self>) {
        self.list.scroll_to(ListOffset {
            item_ix: at + LEAD,
            offset_in_item: px(0.),
        });
        cx.notify();
    }

    /// The rows on screen.
    pub(in crate::screens::thread) fn visible_rows(&self) -> std::ops::Range<usize> {
        let first = self.list.logical_scroll_top().item_ix;
        let bottom = self.list.viewport_bounds().bottom();
        let count = self.list.item_count();
        let is_shown = |at: &usize| {
            let bounds = self.list.bounds_for_item(*at);
            bounds.is_some_and(|bounds| bounds.top() < bottom)
        };
        let end = first + (first..count).take_while(is_shown).count();
        first.saturating_sub(LEAD)..end.saturating_sub(LEAD)
    }

    /// Takes the keyboard when what had it in a row is no longer drawn, so that the keys of
    /// the timeline go on working. `Root` still copies what is selected there.
    pub(super) fn keep_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = window.focused(cx);
        let is_drawn = focused.is_some_and(|focused| focused.is_rendered(window));
        // No focused handle counts too: a row that was dropped took its handle with it.
        if self.had_focus && !is_drawn {
            self.focus.focus(window, cx);
        }
        self.had_focus = self.focus.contains_focused(window, cx);
    }

    pub(super) fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        if modifiers.modified() {
            return;
        }
        let page = (self.list.viewport_bounds().size.height * 0.9).min(OVERDRAW * 0.9);
        match event.keystroke.key.as_str() {
            "pageup" => {
                self.list.pause_following_tail();
                self.list.scroll_by(-page);
                if self.list.logical_scroll_top().item_ix <= NEAR_START {
                    self.load_earlier_unasked(cx);
                }
            }
            "pagedown" => self.list.scroll_by(page),
            "home" => {
                self.list.scroll_to(ListOffset::default());
                self.load_earlier_unasked(cx);
            }
            "end" => self.list.set_follow_mode(FollowMode::Tail),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn load(&mut self, request: HistoryRequest, cx: &mut Context<Self>) {
        let Some(thread) = self.thread(cx) else {
            return;
        };
        // Before the load, so that no row goes while it is on its way.
        self.loads += 1;
        self.follow_hold(cx);
        let work = match &request {
            HistoryRequest::Work(item) => Some(item.clone()),
            _ => None,
        };
        live::run(
            cx,
            move |_| async move { Ok(thread.load_earlier(request).await) },
            move |this, result, cx| {
                this.loads -= 1;
                let loaded = matches!(result, Ok(HistoryResult::Loaded));
                match work {
                    Some(item) if loaded || matches!(result, Ok(HistoryResult::Nothing)) => {
                        this.work.remove(&item);
                    }
                    Some(item) => {
                        this.work.insert(item, WorkLoad::Failed);
                    }
                    None if !loaded => this.revealing = None,
                    None => {}
                }
                this.follow(cx);
                cx.notify();
            },
        );
    }

    /// The reader came close to the oldest turn that is loaded.
    fn load_earlier_unasked(&mut self, cx: &mut Context<Self>) {
        if self.shown.history.error.is_none() {
            self.load_earlier(cx);
        }
    }

    pub(in crate::screens::thread) fn load_earlier(&mut self, cx: &mut Context<Self>) {
        let history = &self.shown.history;
        if history.has_more && !history.loading {
            self.load(HistoryRequest::Earlier, cx);
        }
    }

    pub(super) fn load_work(&mut self, item: &str, cx: &mut Context<Self>) {
        if self.work.get(item) == Some(&WorkLoad::Loading) {
            return;
        }
        self.work.insert(item.to_owned(), WorkLoad::Loading);
        self.load(HistoryRequest::Work(item.to_owned()), cx);
        cx.notify();
    }

    /// Scrolls to an item, which loads the turns back to it first when needed.
    pub(super) fn reveal(&mut self, item: String, cx: &mut Context<Self>) {
        self.revealing = Some(item);
        self.follow_hold(cx);
        self.try_reveal(cx);
    }

    fn try_reveal(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.revealing.clone() else {
            return;
        };
        // A step can be in a group, in the fold of an attempt, in the fold of a turn.
        for _ in 0..4 {
            match self.rows.open_to(&item) {
                Ok(Some(at)) => {
                    self.revealing = None;
                    let window = self.list.viewport_bounds();
                    let row = self.list.bounds_for_item(at + LEAD);
                    let is_shown = row.is_some_and(|row| {
                        row.top() >= window.top() && row.bottom() <= window.bottom()
                    });
                    if !is_shown {
                        self.scroll_to_row(at, cx);
                    }
                    return;
                }
                Ok(None) => self.sync(cx),
                Err(_) => {
                    let history = &self.shown.history;
                    if history.has_more && !history.loading {
                        self.load(HistoryRequest::Through(item), cx);
                    } else if !history.has_more && self.shown.projection.is_some() {
                        self.revealing = None;
                    }
                    return;
                }
            }
        }
        self.revealing = None;
    }

    pub(super) fn open_subagent(&mut self, id: &str, window: &mut Window, cx: &mut App) {
        if let Some(open) = &self.on_subagent {
            open(id, window, cx);
        } else {
            self.open_thread(None, id, cx);
        }
    }

    pub(super) fn open_thread(&mut self, environment: Option<&str>, id: &str, cx: &mut App) {
        let own = self.context.as_ref().map(|context| context.read(cx));
        let own = own.and_then(|context| context.environment_id());
        let active = || Live::get(cx)?.data()?.active_id();
        let environment = environment.or(own).map(str::to_owned).or_else(active);
        if let Some(environment) = environment {
            navigate(format!("/{environment}/{id}"), cx);
        }
    }

    pub(super) fn open_automation(&mut self, task: &str, cx: &mut App) {
        let own = self.context.as_ref().map(|context| context.read(cx));
        let environment = own.and_then(|context| context.environment_id());
        let environment = environment.unwrap_or_default().to_owned();
        navigate(
            format!("/settings/scheduled-tasks?environmentId={environment}&taskId={task}"),
            cx,
        );
    }

    /// Makes the next message a reply to the response of `row`.
    pub(super) fn reply(&mut self, row: &TimelineRow, window: &mut Window, cx: &mut Context<Self>) {
        let Some((composer, context)) = self.composer.clone().zip(self.context.as_ref()) else {
            return;
        };
        let context = context.read(cx);
        let ids = context.environment_id().zip(context.thread_id());
        let record = ids.and_then(|(environment_id, thread_id)| {
            reply::record(&reply::Response {
                environment_id,
                thread_id,
                message_id: row.item.str("messageId")?,
                item_id: &row.key.item,
                text: row.whole_text(),
            })
        });
        let shell = composer.read(cx).shell.clone();
        let title_of = |thread: &str| {
            let snapshot = shell.as_ref()?.snapshot.as_ref()?;
            let held = snapshot.threads.iter().find(|held| held.id() == thread)?;
            held.str("title").map(str::to_owned)
        };
        let answered = self
            .shown
            .projection
            .as_ref()
            .map(|projection| reply::answered_subagents(projection, &row.key.item, title_of));
        let record =
            record.map(|record| reply::with_subagents(record, &answered.unwrap_or_default()));
        if let Some(record) = record {
            composer.update(cx, |composer, cx| composer.reply(record, window, cx));
        }
    }

    /// Keeps the selection that the floating Quote action cites.
    pub(super) fn selection_changed(
        &mut self,
        key: &RowKey,
        target: &QuoteTarget,
        state: &Entity<TextViewState>,
        selection: Option<&TextViewSelection>,
        cx: &mut Context<Self>,
    ) {
        let clear = |this: &mut Self, cx: &mut Context<Self>| {
            if this.quote.as_ref().is_some_and(|quote| quote.key == *key) {
                this.quote = None;
                cx.notify();
            }
        };
        let Some(selection) = selection else {
            clear(self, cx);
            return;
        };
        let Some(range) = selection.source_range.clone() else {
            clear(self, cx);
            return;
        };
        let start = target.offset.saturating_add(range.start);
        let end = target.offset.saturating_add(range.end);
        let base = target.base.as_ref();
        let (Some(prefix), Some(prefix_end)) = (base.get(..start), base.get(..end)) else {
            clear(self, cx);
            return;
        };
        let Some(environment_id) = self
            .context
            .as_ref()
            .and_then(|context| context.read(cx).environment_id().map(str::to_owned))
        else {
            clear(self, cx);
            return;
        };
        let Some(thread_id) = self
            .context
            .as_ref()
            .and_then(|context| context.read(cx).thread_id().map(str::to_owned))
        else {
            clear(self, cx);
            return;
        };
        let citation = reply::citation_for_selection(
            &reply::Response {
                environment_id: &environment_id,
                thread_id: &thread_id,
                message_id: &target.message_id,
                item_id: &target.item_id,
                text: base,
            },
            prefix.encode_utf16().count(),
            prefix_end.encode_utf16().count(),
            &selection.text,
        );
        let Some(citation) = citation else {
            clear(self, cx);
            return;
        };
        let position = selection.position.unwrap_or_else(|| {
            let bounds = state.read(cx).bounds();
            bounds.origin + point(px(8.), px(8.))
        });
        self.quote = Some(QuoteSelection {
            position,
            citation,
            state: state.clone(),
            key: key.clone(),
        });
        cx.notify();
    }

    /// Puts the selected response text in the message being written.
    pub(super) fn quote_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selection) = self.quote.take() else {
            return;
        };
        selection
            .state
            .update(cx, |state, cx| state.clear_selection(cx));
        if let Some(composer) = &self.composer {
            composer.update(cx, |composer, cx| {
                composer.quote_citation(selection.citation, window, cx);
            });
        }
        cx.notify();
    }

    pub(super) fn open_page(&mut self, page: &Page, cx: &mut Context<Self>) {
        self.problem = None;
        cards::open_in_browser(
            page,
            |this: &mut Self, cx| {
                this.problem = Some(mcp_strings::PAGE_UNAVAILABLE.to_owned());
                cx.notify();
            },
            cx,
        );
    }

    pub(super) fn open_diff(&mut self, diff: ToolDiff, cx: &mut App) {
        if let Some(context) = &self.context {
            context.update(cx, |context, cx| context.show_diff(diff, cx));
        }
    }

    pub(super) fn open_panel(&mut self, tab: PanelTab, cx: &mut App) {
        if let Some(context) = &self.context {
            context.update(cx, |_, cx| cx.emit(ThreadEvent::OpenPanel(tab)));
        }
    }

    fn open_link(&mut self, link: MarkdownLinkKind, cx: &mut Context<Self>) {
        match link {
            MarkdownLinkKind::File(file) => {
                let line = file.position.line.and_then(|line| line.try_into().ok());
                let path = file.workspace_relative_path.unwrap_or(file.position.path);
                self.open_panel(PanelTab::File { path, line }, cx);
            }
            MarkdownLinkKind::Thread(thread) => {
                self.open_thread(thread.environment_id.as_deref(), &thread.thread_id, cx);
            }
            MarkdownLinkKind::Citation(cited) => {
                let own = self
                    .context
                    .as_ref()
                    .and_then(|context| context.read(cx).thread_id());
                if own.is_none_or(|own| own == cited.thread_id) {
                    self.reveal(cited.message_id, cx);
                } else {
                    self.open_thread(Some(&cited.environment_id), &cited.thread_id, cx);
                }
            }
            MarkdownLinkKind::External(url) => open_link(&url, self.context.as_ref(), cx),
            MarkdownLinkKind::Other(url) => {
                self.problem = Some(strings::link_failed(&url));
                cx.notify();
            }
        }
    }

    /// `canForkProjectedAssistantItem`
    pub(super) fn can_fork(&self, row: &TimelineRow, cx: &App) -> bool {
        let item = &row.item;
        let is_finished = item.str("type") == Some("assistant_message")
            && item.str("runId").is_some()
            && item.str("status") == Some("completed");
        let sessions = self.shown.projection.as_ref();
        let session = sessions.and_then(|shown| shown.provider_sessions.last());
        let capabilities = session.and_then(|session| session.get("capabilities"));
        let is_able = capabilities.is_none_or(|able| {
            let has = |path: &str| able.pointer(path) == Some(&Value::Bool(true));
            has("/context/supportsFullThreadHandoff")
                || (has("/threads/canForkThread")
                    && has("/threads/canForkFromTurn")
                    && able
                        .pointer("/identity/nativeThreadIds")
                        .is_some_and(|ids| ids == "strong"))
        });
        !self.is_watched && is_finished && is_able && (self.context.is_none() || self.may_fork(cx))
    }

    fn may_fork(&self, cx: &App) -> bool {
        let data = Live::get(cx).and_then(Live::data);
        let environment = data.and_then(|data| data.environment(None).ok());
        environment.is_some_and(|environment| {
            environment
                .check_permission(DISPATCH, &json!({"type": "thread.fork"}))
                .is_ok()
        })
    }

    pub(super) fn fork(&mut self, row: &TimelineRow, cx: &mut Context<Self>) {
        let thread = self.shown.projection.as_ref().map(|shown| &shown.thread);
        let (Some(thread), Some(run)) = (thread, row.item.str("runId")) else {
            return;
        };
        let (Ok(command), Ok(target)) = (uuid_v4(), uuid_v4()) else {
            self.problem = Some(strings::FORK_FAILED.to_owned());
            return;
        };
        let title = thread.str("title").unwrap_or_default();
        let command = json!({
            "type": "thread.fork",
            "commandId": command,
            "createdBy": "user",
            "creationSource": "web",
            "sourceThreadId": thread.id(),
            "targetThreadId": target,
            "sourcePoint": {"type": "run", "runId": run},
            "title": format!("{title} fork"),
        });
        self.forking = Some(run.to_owned());
        self.problem = None;
        cx.notify();
        live::call(cx, DISPATCH, command, move |this, result, cx| {
            this.forking = None;
            match result {
                Ok(_) => this.open_thread(None, &target, cx),
                Err(error) => {
                    this.problem = Some(format!("{} {error}", strings::FORK_FAILED));
                }
            }
            cx.notify();
        });
    }
}
