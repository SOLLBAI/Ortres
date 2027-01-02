//! The sidebar: every project and thread of the server (`Sidebar.tsx`, folder layout).
//!
//! The rows are worked out in `list.rs` only when the server's data, a preference or a choice made
//! here changed, and drawn by a `uniform_list`, so only the visible ones cost anything.

mod actions;
mod card;
mod cards;
pub(crate) mod commands;
mod default_project;
mod drafts;
mod extras;
mod flat;
mod groups;
mod icon;
mod list;
mod marks;
pub(crate) mod menu;
pub(crate) mod merge;
pub(crate) mod model;
mod older;
pub(crate) mod picker;
mod rows;
pub(crate) mod search;
mod snooze;
mod strings;
#[cfg(test)]
mod tests;

pub(super) use default_project::new_thread_path;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::input::{InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Icon, button::ButtonVariants as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::connection::ConnectionStatus;
use ortres_client::store::{OlderSettled, Row, ShellSnapshot, ShellState, ShellStatus};
use serde_json::Value;

use crate::data::{LOCAL_ENVIRONMENT, ORCHESTRATION_READ};
use crate::live::commands::{holds, now_ms};
use crate::live::{Live, save_preferences};
use crate::screens::add_project;
use crate::screens::thread::composer;
use crate::shell::{navigate, shortcuts};
use crate::theme::Theme;
use crate::ui::input::input_state;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, InputField, InputSize, Spinner};
pub(crate) use actions::{encode, project_settings, worktree_name};
pub use list::instance_name;
pub use rows::{Tone, status_label};

use list::{Entry, Flat, Kind, List, Settings, Shelf, View};
use picker::{Item, Picker, PickerEvent};

/// The main area of a page with no other screen; the sidebar itself is drawn by the shell.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

/// One for each window: each marks the thread that its own window shows.
#[derive(Default)]
struct Sidebars(HashMap<WindowId, Entity<SidebarView>>);

impl Global for Sidebars {}

/// The sidebar of this window. The header of a thread uses its menu too, also while the list is
/// hidden.
pub fn shared(theme: &Theme, window: &mut Window, cx: &mut App) -> Entity<SidebarView> {
    let id = window.window_handle().window_id();
    let held = cx.try_global::<Sidebars>();
    if let Some(sidebar) = held.and_then(|held| held.0.get(&id)) {
        return sidebar.clone();
    }
    let theme = theme.clone();
    let sidebar = cx.new(|cx| SidebarView::live(theme, window, cx));
    cx.default_global::<Sidebars>()
        .0
        .insert(id, sidebar.clone());
    sidebar
}

/// Lets the sidebar of a closed window go.
pub fn forget(window: WindowId, cx: &mut App) {
    if cx.has_global::<Sidebars>() {
        cx.global_mut::<Sidebars>().0.remove(&window);
    }
}

pub fn set_theme(theme: &Theme, cx: &mut App) {
    let held = cx.try_global::<Sidebars>();
    let sidebars: Vec<_> = held
        .into_iter()
        .flat_map(|held| held.0.values().cloned())
        .collect();
    for sidebar in sidebars {
        let theme = theme.clone();
        sidebar.update(cx, |sidebar, cx| {
            sidebar.theme = theme;
            // Other text sizes make other row heights.
            sidebar.scroll.remeasure();
            cx.notify();
        });
    }
}

pub const SCREEN_ID: &str = "C3";
pub const IMPLEMENTED: bool = true;

const MINUTE_MS: i64 = 60_000;
const COLLAPSED_KEY: &str = "sidebarCollapsedProjects";
const ALL: &str = "all";
const ADD: &str = "add";
/// The web app's keys for the shelves of the list without folders.
const SETTLED_EXPANDED_KEY: &str = "ortres:sidebar:done-expanded";
const WORKING_EXPANDED_KEY: &str = "ortres:sidebar:working-expanded";

struct Rename {
    thread_id: String,
    input: Entity<InputState>,
    _input: Subscription,
}

struct RenameGroup {
    id: String,
    thread_ids: Vec<String>,
    input: Entity<InputState>,
    _input: Subscription,
}

/// The changes the footer still offers to take back.
struct Undo {
    word: &'static str,
    steps: Vec<UndoStep>,
    _expiry: Task<()>,
}

enum UndoStep {
    Thread { id: String, op: commands::Op },
    Draft(composer::state::DiscardedDraft),
}

pub struct SidebarView {
    theme: Theme,
    shell: Option<Arc<ShellState>>,
    config: Option<Arc<Value>>,
    preferences: Value,
    connection: Option<ConnectionStatus>,
    /// The app's own environment.
    environment_id: String,
    /// The environments the rows come from.
    sources: merge::Sources,
    can_read: bool,
    settings: Settings,
    list: List,
    now_ms: i64,
    /// Recorded data keeps its own time.
    fixed_time: bool,
    open_thread: Option<String>,
    collapsed: HashSet<String>,
    scope: Vec<String>,
    snoozed_expanded: bool,
    working_expanded: bool,
    settled_expanded: bool,
    settled_count: usize,
    inbox: flat::Inbox,
    /// Draws again when a thread's grace as working runs out.
    inbox_wake: Option<Task<()>>,
    extras: extras::Extras,
    /// The rows the list element measured, as (key, shape).
    measured: Vec<(String, u8)>,
    search: Entity<InputState>,
    /// The search result that Enter opens.
    highlighted: usize,
    rename: Option<Rename>,
    rename_group: Option<RenameGroup>,
    selected: Vec<String>,
    /// Where a Shift+click starts from.
    anchor: Option<String>,
    older: older::Older,
    pictures: icon::Pictures,
    /// Threads with something written and not sent.
    unsent: HashSet<String>,
    undo: Option<Undo>,
    picker: Option<(Entity<Picker>, Subscription)>,
    scroll: ListState,
    focus: HashMap<String, FocusHandle>,
    _subscriptions: Vec<Subscription>,
    _tick: Option<Task<()>>,
}

impl SidebarView {
    fn empty(theme: Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = input_state(window, cx, strings::SEARCH);
        let typed = cx.subscribe(&search, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                this.highlighted = 0;
                this.rebuild(cx);
            }
            InputEvent::PressEnter { .. } => {
                if let Some(id) = this.result(this.highlighted) {
                    this.open(&id, cx);
                }
            }
            InputEvent::Focus | InputEvent::Blur => {}
        });
        Self {
            theme,
            shell: None,
            config: None,
            preferences: Value::Null,
            connection: None,
            environment_id: LOCAL_ENVIRONMENT.to_owned(),
            sources: merge::Sources::default(),
            can_read: true,
            settings: Settings::default(),
            list: List::default(),
            now_ms: now_ms(),
            fixed_time: false,
            open_thread: None,
            collapsed: HashSet::new(),
            scope: Vec::new(),
            snoozed_expanded: false,
            working_expanded: false,
            settled_expanded: false,
            settled_count: flat::SETTLED_INITIAL,
            inbox: flat::Inbox::default(),
            inbox_wake: None,
            extras: extras::Extras::default(),
            measured: Vec::new(),
            search,
            highlighted: 0,
            rename: None,
            rename_group: None,
            selected: Vec::new(),
            anchor: None,
            older: older::Older::default(),
            pictures: icon::Pictures::default(),
            unsent: HashSet::new(),
            undo: None,
            picker: None,
            scroll: ListState::new(0, ListAlignment::Top, px(200.)),
            focus: HashMap::new(),
            _subscriptions: vec![typed],
            _tick: None,
        }
    }

    pub fn live(theme: Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::empty(theme, window, cx);
        this._subscriptions
            .push(cx.observe_global::<Live>(Self::follow));
        this._tick = Some(cx.spawn(async move |this, cx| {
            loop {
                let now = now_ms();
                let minute = MINUTE_MS - now.rem_euclid(MINUTE_MS);
                // A snoozed thread comes back on its second, not on the next whole minute.
                let Ok(wake) = this.read_with(cx, |this, _| this.list.next_wake_ms) else {
                    return;
                };
                let wake = wake.map_or(minute, |wake| (wake - now).clamp(1, minute));
                let wait = Duration::from_millis(wake.unsigned_abs());
                cx.background_executor().timer(wait).await;
                // Ages, wake times and "today" move with the minute.
                if this.update(cx, |this, cx| this.rebuild(cx)).is_err() {
                    return;
                }
            }
        }));
        this.follow(cx);
        this
    }

    /// The sidebar on recorded data, for pictures and tests.
    pub fn recorded(theme: Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let recorded: Value =
            serde_json::from_str(include_str!("fixture.json")).unwrap_or(Value::Null);
        let rows = |name: &str| -> Arc<Vec<Row>> {
            let rows = recorded.get(name).and_then(Value::as_array);
            Arc::new(rows.into_iter().flatten().cloned().map(Row::from).collect())
        };
        let older = recorded.get("olderSettled").map(|older| {
            let counts = older.get("counts").and_then(Value::as_object);
            Arc::new(OlderSettled {
                before: model::field(older, "before").unwrap_or_default().to_owned(),
                counts: counts
                    .into_iter()
                    .flatten()
                    .filter_map(|(project, count)| Some((project.clone(), count.as_u64()?)))
                    .collect(),
                ..OlderSettled::default()
            })
        });
        let snapshot = ShellSnapshot {
            projects: rows("projects"),
            threads: rows("threads"),
            older_settled: older,
            ..ShellSnapshot::default()
        };
        let mut this = Self::empty(theme, window, cx);
        this.shell = Some(Arc::new(ShellState {
            snapshot: Some(snapshot),
            status: ShellStatus::Live,
            error: None,
        }));
        this.config = recorded.get("config").cloned().map(Arc::new);
        this.connection = Some(ConnectionStatus::Connected);
        this.now_ms = recorded
            .get("nowMs")
            .and_then(Value::as_i64)
            .unwrap_or_default();
        this.open_thread = model::field(&recorded, "openThread").map(str::to_owned);
        let collapsed = recorded.get("collapsed").cloned().unwrap_or_default();
        this.preferences = serde_json::json!({ COLLAPSED_KEY: collapsed });
        this.fixed_time = true;
        this.read_settings();
        this.rebuild(cx);
        this
    }

    /// A connected workspace with nothing in it yet, for pictures and tests.
    pub fn without_projects(theme: Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::empty(theme, window, cx);
        this.shell = Some(Arc::new(ShellState {
            snapshot: Some(ShellSnapshot::default()),
            status: ShellStatus::Live,
            error: None,
        }));
        this.connection = Some(ConnectionStatus::Connected);
        this.fixed_time = true;
        this.read_settings();
        this.rebuild(cx);
        this
    }

    /// Whether any project exists; New thread is off until then.
    pub fn has_projects(&self) -> bool {
        let snapshot = self
            .shell
            .as_ref()
            .and_then(|shell| shell.snapshot.as_ref());
        snapshot.is_some_and(|snapshot| !snapshot.projects.is_empty())
    }

    /// Reads what [`Live`] has now; nothing is worked out again when none of it is new.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some(live) = Live::get(cx) else {
            return;
        };
        let views = live.environments();
        let connection = live.connection();
        let preferences = live.preferences().values();
        let new_preferences = (*preferences != self.preferences).then(|| preferences.clone());
        let can_read = self.connection.is_none() || holds(cx, ORCHESTRATION_READ);
        let changed = self.sources.update(views) || new_preferences.is_some();
        if !changed && connection == self.connection && can_read == self.can_read {
            return;
        }
        self.connection = connection;
        self.can_read = can_read;
        if changed {
            self.shell = self.sources.shell();
            self.config = self.sources.own_config();
            if let Some(preferences) = new_preferences {
                self.preferences = preferences;
            }
            self.read_settings();
            self.rebuild(cx);
        }
        cx.notify();
    }

    fn read_settings(&mut self) {
        self.settings = Settings::read(self.config.as_deref(), &self.preferences);
        if let Some(preferred) = self.preferences["defaultThreadEnvironmentId"].as_str() {
            self.settings.preferred_projects = self
                .sources
                .snapshots()
                .filter(|(environment, _)| *environment == preferred)
                .flat_map(|(_, snapshot)| snapshot.projects.iter())
                .map(|project| project.id().to_owned())
                .collect();
        }
        self.collapsed = self
            .preferences
            .get(COLLAPSED_KEY)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|key| key.as_str().map(str::to_owned))
            .collect();
        self.working_expanded = self.preference(WORKING_EXPANDED_KEY, false);
        self.settled_expanded = self.preference(SETTLED_EXPANDED_KEY, false);
        if let Some(id) = self
            .config
            .as_ref()
            .and_then(|config| config.get("environment")?.get("environmentId")?.as_str())
        {
            self.environment_id = id.to_owned();
        }
    }

    fn query(&self, cx: &App) -> SharedString {
        self.search.read(cx).value()
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        if !self.fixed_time {
            self.now_ms = now_ms();
        }
        self.follow_inbox(cx);
        self.list = match self.snapshot() {
            Some(snapshot) => list::build(
                snapshot,
                &self.environment_id,
                &self.settings,
                &View {
                    collapsed: Some(&self.collapsed),
                    scope: &self.scope,
                    snoozed_expanded: self.snoozed_expanded,
                    query: &self.query(cx),
                    open_thread: self.open_thread.as_deref(),
                    machines: &self.sources.ids(),
                    flat: Flat {
                        working_shelf: self.preference("sidebarWorkingShelfEnabled", true),
                        working_expanded: self.working_expanded,
                        settled_expanded: self.settled_expanded,
                        settled_count: self.settled_count,
                        inbox: Some(&self.inbox),
                    },
                },
                self.now_ms,
                strings::NO_PROJECT,
            ),
            None => List::default(),
        };
        // Another machine has providers of its own.
        for entry in &mut self.list.entries {
            if let list::Entry::Thread { row, .. } = entry
                && let Some(config) = self.sources.config_of(&row.id)
            {
                row.name_provider(config);
            }
        }
        let instances: HashSet<&str> = self
            .list
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Thread {
                    row,
                    kind: Kind::Card,
                    ..
                } => row.instance.as_deref(),
                _ => None,
            })
            .collect();
        self.list.shows_card_providers = instances.len() > 1;
        if !self.fixed_time {
            self.follow_extras(cx);
        }
        let rows: HashSet<String> = self.list.entries.iter().map(rows::entry_key).collect();
        self.focus.retain(|key, _| rows.contains(key));
        let shown = &rows;
        self.selected
            .retain(|id| shown.contains(&rows::thread_key(id)));
        let last = self.list.entries.len().saturating_sub(1);
        self.highlighted = self.highlighted.min(last);
        self.recount_older(cx);
        cx.notify();
    }

    /// Keeps the Working shelf's membership, which outlasts a run by a moment.
    fn follow_inbox(&mut self, cx: &mut Context<Self>) {
        self.inbox_wake = None;
        let shelf = self.settings.flat && self.preference("sidebarWorkingShelfEnabled", true);
        let Some(shell) = self.shell.clone().filter(|_| shelf) else {
            self.inbox = flat::Inbox::default();
            return;
        };
        let Some(snapshot) = &shell.snapshot else {
            return;
        };
        self.inbox.observe(&snapshot.threads, self.now_ms);
        if let Some(deadline) = self.inbox.next_deadline().filter(|_| !self.fixed_time) {
            let wait = Duration::from_millis((deadline - self.now_ms).max(1).unsigned_abs());
            self.inbox_wake = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |this, cx| this.rebuild(cx));
            }));
        }
    }

    fn toggle_shelf(&mut self, shelf: Shelf, cx: &mut Context<Self>) {
        let (held, key) = match shelf {
            Shelf::Working => (&mut self.working_expanded, WORKING_EXPANDED_KEY),
            Shelf::Settled => (&mut self.settled_expanded, SETTLED_EXPANDED_KEY),
        };
        *held = !*held;
        let open = *held;
        self.rebuild(cx);
        if !self.fixed_time {
            let _ = save_preferences(cx, &[(key, Value::Bool(open))]);
        }
    }

    /// Shows another page of settled threads, reading older ones when the shell's run out.
    fn show_more(&mut self, project_ids: &[String], cx: &mut Context<Self>) {
        self.settled_count += flat::SETTLED_PAGE;
        if !project_ids.is_empty() {
            self.load_older(rows::SETTLED_SCOPE.to_owned(), project_ids, cx);
        }
        self.rebuild(cx);
    }

    /// Tells the list element which rows changed, so it keeps its place and measures them again.
    fn measure(&mut self) {
        let shapes: Vec<(String, u8)> = self
            .list
            .entries
            .iter()
            .map(|entry| {
                let shape = match entry {
                    Entry::Thread { row, kind, nested } => {
                        let two_lines = *nested && self.settings.multiline_rows;
                        let meta = (two_lines || *kind == Kind::Card) && self.has_meta(row);
                        u8::from(meta) + 2 * u8::from(two_lines) + 4 * u8::from(*kind == Kind::Card)
                    }
                    Entry::Shelf {
                        expanded, count, ..
                    } => u8::from(*expanded && *count > 0),
                    _ => 0,
                };
                (rows::entry_key(entry), shape)
            })
            .collect();
        if shapes == self.measured {
            return;
        }
        let head = shapes
            .iter()
            .zip(&self.measured)
            .take_while(|(new, old)| new == old)
            .count();
        let tail = shapes[head..]
            .iter()
            .rev()
            .zip(self.measured[head..].iter().rev())
            .take_while(|(new, old)| new == old)
            .count();
        self.scroll
            .splice(head..self.measured.len() - tail, shapes.len() - head - tail);
        self.measured = shapes;
    }

    fn snapshot(&self) -> Option<&ShellSnapshot> {
        self.shell.as_ref()?.snapshot.as_ref()
    }

    fn thread(&self, id: &str) -> Option<&Row> {
        self.snapshot()?.threads.iter().find(|row| row.id() == id)
    }

    fn project(&self, id: &str) -> Option<&Row> {
        self.snapshot()?.projects.iter().find(|row| row.id() == id)
    }

    /// The environment of a project or thread; recorded rows are the own one's.
    fn environment_of(&self, id: &str) -> String {
        let owner = self.sources.environment_of(id);
        owner.unwrap_or(&self.environment_id).to_owned()
    }

    /// The server settings and capabilities that hold for a project or thread.
    fn config_of(&self, id: &str) -> Option<&Value> {
        self.sources.config_of(id).or(self.config.as_deref())
    }

    /// Whether a visited thread is still in this window's active shell rows.
    pub(super) fn has_recent_thread(&self, environment_id: &str, thread_id: &str) -> bool {
        self.thread(thread_id).is_some_and(|thread| {
            thread.str("archivedAt").is_none()
                && self
                    .sources
                    .environment_of(thread_id)
                    .is_none_or(|owner| owner == environment_id)
        })
    }

    pub(super) fn recent_thread_label(&self, thread_id: &str) -> String {
        self.thread(thread_id)
            .and_then(|thread| thread.str("title"))
            .filter(|title| !title.is_empty())
            .unwrap_or(thread_id)
            .to_owned()
    }

    /// Which thread the page beside the sidebar shows.
    pub fn set_open_thread(&mut self, thread_id: Option<&str>, cx: &mut Context<Self>) {
        if self.open_thread.as_deref() != thread_id {
            self.open_thread = thread_id.map(str::to_owned);
            self.rebuild(cx);
        }
    }

    /// The thread of a search result.
    fn result(&self, index: usize) -> Option<String> {
        match self.list.entries.get(index)? {
            Entry::Thread { row, .. } => Some(row.id.clone()),
            _ => None,
        }
    }

    fn open(&mut self, thread_id: &str, cx: &mut Context<Self>) {
        self.selected.clear();
        self.anchor = Some(thread_id.to_owned());
        navigate(
            format!("/{}/{thread_id}", self.environment_of(thread_id)),
            cx,
        );
        cx.notify();
    }

    fn preference(&self, key: &str, default: bool) -> bool {
        self.preferences
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(default)
    }

    fn toggle_folder(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.collapsed.remove(key) {
            self.collapsed.insert(key.to_owned());
        }
        let mut keys: Vec<&String> = self.collapsed.iter().collect();
        keys.sort_unstable();
        let keys = serde_json::json!(keys);
        self.rebuild(cx);
        // The folder also closes when the file cannot be written; it only opens again next time.
        if !self.fixed_time {
            let _ = save_preferences(cx, &[(COLLAPSED_KEY, keys)]);
        }
    }

    fn set_scope(&mut self, scope: Vec<String>, cx: &mut Context<Self>) {
        self.scope = scope;
        self.rebuild(cx);
        self.refresh_picker(cx);
    }

    fn scope_items(&self) -> Vec<Item> {
        let mut items = vec![
            Item::new(ALL, strings::ALL_PROJECTS)
                .icon(IconName::Folders)
                .selected(self.scope.is_empty()),
        ];
        items.extend(self.list.projects.iter().map(|(key, title)| {
            Item::new(key.clone(), title.clone())
                .icon(IconName::Folder)
                .selected(self.scope.contains(key))
        }));
        items.push(
            Item::new(ADD, strings::ADD_PROJECT)
                .icon(IconName::FolderPlus)
                .always(),
        );
        items
    }

    fn refresh_picker(&mut self, cx: &mut Context<Self>) {
        if let Some((picker, _)) = &self.picker {
            let items = self.scope_items();
            picker.update(cx, |picker, cx| picker.set_items(items, cx));
        }
    }

    fn open_picker(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if !open {
            self.picker = None;
            return;
        }
        let items = self.scope_items();
        let picker = cx.new(|cx| {
            Picker::new(
                strings::SEARCH_PROJECTS,
                strings::NO_MATCHING_PROJECTS,
                items,
                window,
                cx,
            )
        });
        let picked = cx.subscribe(&picker, |this, _, event: &PickerEvent, cx| {
            let PickerEvent::Picked { value, shift } = event else {
                return;
            };
            let key = value.to_string();
            match (key.as_str(), *shift) {
                (ALL, _) => this.set_scope(Vec::new(), cx),
                (ADD, _) => add_project::request(add_project::Start::Machine, cx),
                (_, false) => this.set_scope(vec![key], cx),
                (_, true) => {
                    let mut scope = this.scope.clone();
                    match scope.iter().position(|held| *held == key) {
                        Some(at) => {
                            scope.remove(at);
                        }
                        None => scope.push(key),
                    }
                    this.set_scope(scope, cx);
                    return;
                }
            }
            this.picker = None;
            cx.notify();
        });
        self.picker = Some((picker, picked));
    }

    fn scope_names(&self) -> Vec<&str> {
        self.list
            .projects
            .iter()
            .filter(|(key, _)| self.scope.contains(key))
            .map(|(_, title)| title.as_str())
            .collect()
    }

    fn step_result(&mut self, down: bool, cx: &mut Context<Self>) {
        let last = self.list.entries.len().saturating_sub(1);
        self.highlighted = if down {
            (self.highlighted + 1).min(last)
        } else {
            self.highlighted.saturating_sub(1)
        };
        cx.stop_propagation();
        self.scroll.scroll_to_reveal_item(self.highlighted);
        cx.notify();
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let searching = !self.query(cx).is_empty();
        let names = self.scope_names();
        let projects = if names.is_empty() {
            strings::PROJECTS.to_owned()
        } else {
            strings::PROJECTS_CHOSEN.replace("{projects}", &names.join(", "))
        };
        let picker = self.picker.as_ref().map(|(picker, _)| picker.clone());
        let search = h_flex()
            .id("sidebar-search")
            .flex_1()
            .min_w_0()
            .h(px(32.))
            .px_2()
            .font_weight(FontWeight::MEDIUM)
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| this.step_result(false, cx)))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| this.step_result(true, cx)))
            .child(
                Icon::new(IconName::Search)
                    .size_4()
                    .flex_none()
                    .text_color(self.theme.colors.sidebar_icon_color),
            )
            .child(
                div().flex_1().min_w_0().child(
                    InputField::new("sidebar-search-field", self.search.clone())
                        .borderless()
                        .size(InputSize::Sm)
                        .aria_label(strings::SEARCH_THREADS),
                ),
            )
            .when(searching, |row| {
                row.child(
                    IconButton::new("sidebar-search-clear", IconName::X)
                        .label(strings::CLEAR_SEARCH)
                        .tooltip(strings::CLEAR_SEARCH)
                        .variant(ButtonVariant::GhostMuted)
                        .size(ButtonSize::IconXs)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.search
                                .update(cx, |search, cx| search.set_value("", window, cx));
                            this.rebuild(cx);
                        })),
                )
            });
        let has_projects = self.has_projects();
        let scope = has_projects.then(|| {
            Popover::new("sidebar-projects")
                .anchor(Anchor::TopRight)
                .trigger(
                    gpui_kit::component::button::Button::new("sidebar-projects-button")
                        .icon(IconName::Folder)
                        .ghost()
                        .size_7()
                        .accessibility_label(projects.clone())
                        .tooltip(projects),
                )
                .open(picker.is_some())
                .on_open_change(cx.listener(|this, open: &bool, window, cx| {
                    this.open_picker(*open, window, cx);
                }))
                .content(move |_, _, _| div().children(picker.clone()))
        });
        let buttons = h_flex()
            .flex_shrink_0()
            .text_color(self.theme.colors.sidebar_icon_color)
            .children(scope)
            .child(
                IconButton::new("sidebar-new-thread-icon", IconName::SquarePen)
                    .label(strings::NEW_THREAD)
                    .tooltip(shortcuts::hint(strings::NEW_THREAD, "chat.new", cx))
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::IconSm)
                    .disabled(!has_projects)
                    .on_click(cx.listener(|this, _, _, cx| this.new_thread(None, cx))),
            );
        h_flex().px_2().pb_2().gap_1().child(search).child(buttons)
    }

    /// What stands in for the rows; `None` when there are some.
    fn vacant(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let muted = self.theme.colors.sidebar_muted_foreground;
        let note = |text: String| {
            v_flex()
                .w_full()
                .px_3()
                .py_6()
                .gap_2()
                .items_center()
                .text_center()
                .text_color(muted)
                .child(text)
        };
        let text = |text: &str| Some(note(text.to_owned()).into_any_element());
        if !self.can_read {
            return text(strings::NO_PERMISSION);
        }
        let Some(shell) = &self.shell else {
            return text(strings::NOT_CONNECTED);
        };
        let Some(snapshot) = &shell.snapshot else {
            if let Some(error) = &shell.error {
                return text(error);
            }
            if !matches!(
                self.connection,
                Some(ConnectionStatus::Connected | ConnectionStatus::Connecting { .. })
            ) {
                return text(strings::NOT_CONNECTED);
            }
            let loading = note(strings::LOADING.to_owned()).child(Spinner::new("sidebar-loading"));
            return Some(loading.into_any_element());
        };
        if !self.list.entries.is_empty() {
            return None;
        }
        if !self.query(cx).trim().is_empty() {
            return text(strings::NO_THREADS_FOUND);
        }
        if snapshot.projects.is_empty() {
            let hover = self.theme.colors.sidebar_row_hover;
            let over = self.theme.colors.sidebar_foreground;
            // The web's own small bordered button, not one of its sizes.
            let add = h_flex()
                .id("sidebar-add-project")
                .role(Role::Button)
                .aria_label(strings::ADD_PROJECT)
                .tab_index(0)
                .gap_1p5()
                .px_2p5()
                .py_1()
                .rounded(self.theme.sizes.radius_md)
                .border_1()
                .border_color(self.theme.colors.sidebar_border)
                .text_size(self.theme.typography.text_2xs)
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .hover(move |button| button.bg(hover).text_color(over))
                .child(Icon::new(IconName::Plus).size(px(12.)))
                .child(strings::ADD_PROJECT)
                .on_click(|_, _, cx| add_project::request(add_project::Start::Machine, cx));
            let empty = v_flex()
                .w_full()
                .px_2()
                .py_6()
                .gap_2()
                .items_center()
                .text_center()
                .text_xs()
                .text_color(muted)
                .child(strings::NO_PROJECTS_YET)
                .child(add);
            return Some(empty.into_any_element());
        }
        let names = self.scope_names();
        let message = match names.as_slice() {
            [] => return text(strings::NO_THREADS_YET),
            [one] => strings::NO_THREADS_IN.replace("{project}", one),
            _ => strings::NO_THREADS_IN_THESE.to_owned(),
        };
        let all = Button::new("sidebar-all-projects")
            .label(strings::SHOW_ALL_PROJECTS)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .on_click(cx.listener(|this, _, _, cx| this.set_scope(Vec::new(), cx)));
        Some(note(message).child(all).into_any_element())
    }

    fn render_undo(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let undo = self.undo.as_ref()?;
        let drafts = undo
            .steps
            .iter()
            .all(|step| matches!(step, UndoStep::Draft(_)));
        let text = if drafts {
            match undo.steps.len() {
                1 => strings::UNDO_DRAFT_ONE.to_owned(),
                count => strings::UNDO_DRAFT_MANY.replace("{count}", &count.to_string()),
            }
        } else {
            match undo.steps.len() {
                1 => strings::UNDO_ONE.replace("{action}", undo.word),
                count => strings::UNDO_MANY
                    .replace("{action}", undo.word)
                    .replace("{count}", &count.to_string()),
            }
        };
        Some(
            h_flex()
                .px_3()
                .py_1()
                .gap_2()
                .justify_between()
                .border_t_1()
                .border_color(self.theme.colors.sidebar_border)
                .text_xs()
                .child(
                    h_flex()
                        .gap_1()
                        .child(Icon::new(IconName::Check).size(px(12.)))
                        .child(text),
                )
                .child(
                    Button::new("sidebar-undo")
                        .label(strings::UNDO)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.take_back(window.window_handle(), cx);
                        })),
                ),
        )
    }
}

impl Render for SidebarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (unsent, drafts) = composer::state::unsent(window, cx);
        self.unsent = unsent;
        let drafts: Vec<AnyElement> = drafts
            .into_iter()
            .map(|draft| self.render_draft(draft, cx))
            .collect();
        let body = match self.vacant(cx) {
            Some(vacant) => vacant,
            None => {
                self.measure();
                let inset = self.theme.sizes.sidebar_content_inset;
                let row = cx.processor(move |this: &mut Self, index, window, cx| {
                    let row = this.render_entry(index, window, cx);
                    div()
                        .w_full()
                        .px(inset)
                        .py(px(0.5))
                        .children(row)
                        .into_any_element()
                });
                list(self.scroll.clone(), row)
                    .size_full()
                    .min_h(crate::ui::LEAST_LIST_HEIGHT)
                    .into_any_element()
            }
        };
        v_flex()
            .id("sidebar-threads")
            .size_full()
            .text_color(self.theme.colors.sidebar_foreground)
            .text_sm()
            .child(self.render_header(cx))
            .children(drafts)
            .child(
                div()
                    .id("sidebar-list")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .on_key_down(cx.listener(Self::on_list_key))
                    .child(body),
            )
            .children(self.render_undo(cx))
    }
}
