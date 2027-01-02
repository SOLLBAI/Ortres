//! The command palette (U5), drawn like the web app's `CommandPalette`: a search field over
//! actions, threads and projects, moved through with the keyboard.

pub mod found;
pub mod items;
mod recent;
pub mod strings;

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::input::{Backspace, Enter, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Icon, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::store::{Row, ShellState, ShellStatus};
use ortres_shared::palette_search::{picked_query, split_search_text};
use serde_json::{Value, json};

use self::found::{Conversation, Themes};
use self::items::{Excerpt, Face, Group, Item, Page, Run, Source, Unfolded};
use crate::data::{ORCHESTRATION_OPERATE, StreamWatch};
use crate::live::commands::{
    detach_sessions_in, dispatch_in, holds, new_id, notify, notify_failure, now_ms,
};
use crate::live::{self, Live};
use crate::screens::add_project;
use crate::screens::agents::kit::{AvatarSize, avatar};
use crate::screens::agents::workspace::Workspace;
use crate::screens::settings::themes::{self, Library};
use crate::screens::thread::composer::{profile, state::prompt_links};
use crate::screens::thread::find;
use crate::screens::thread::page::{PanelTab, ThreadContext, ThreadEvent};
use crate::screens::thread::panel::linked::open_link_dialog;
use crate::screens::thread::timeline::visits;
use crate::screens::worktrees::parallel::ParallelWorktrees;
use crate::shell::no_projects;
use crate::shell::route::Route;
use crate::shell::settings_nav::model::Availability;
use crate::shell::shortcuts::{self, ModifierState, ShortcutContext};
use crate::shell::sidebar::merge::Sources;
use crate::teams::{TeamEvent, Teams};
use crate::theme::Theme;
use crate::ui::input::input_state;
use crate::ui::{ButtonSize, ButtonVariant, IconButton, InputField, Spinner};

pub const SCREEN_ID: &str = "U5";
pub const IMPLEMENTED: bool = true;

/// The palette is a dialog over a thread, so its address shows the thread page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

const WIDTH: f32 = 576.0;
/// The web panel is 420 px tall at most: this much of it is the list.
const LIST_HEIGHT: f32 = 328.0;
const LIST_PADDING: f32 = 8.0;
const LABEL_HEIGHT: f32 = 28.0;
const ROW_HEIGHT: f32 = 32.0;
const TALL_ROW_HEIGHT: f32 = 48.0;

const SEARCH_THREADS: &str = "orchestration.searchThreads";
const MAX_QUERY: usize = 200;
const PROFILE_WAIT: Duration = Duration::from_millis(250);
/// How long typing rests before the server searches the messages.
const TYPING_REST: Duration = Duration::from_millis(200);

/// What was typed when a search of its own took the palette's place.
#[derive(Default)]
struct Left(String);

impl Global for Left {}

/// Opens the palette again after the search it opened.
pub fn open_again(theme: &Theme, route: &Route, window: &mut Window, cx: &mut App) {
    let typed = std::mem::take(&mut cx.default_global::<Left>().0);
    open(theme, route, Page::Root, &typed, window, cx);
}

/// Opens the palette over the page at `route`.
pub fn open(
    theme: &Theme,
    route: &Route,
    page: Page,
    typed: &str,
    window: &mut Window,
    cx: &mut App,
) {
    if window.has_active_dialog(cx) {
        return;
    }
    let (theme, route) = (theme.clone(), route.clone());
    let palette = cx.new(|cx| {
        let mut palette = Palette::new(theme, route, window, cx);
        if page != Page::Root {
            palette.show_page(page, window, cx);
        }
        if !typed.is_empty() {
            let typed = typed.to_owned();
            palette
                .input
                .update(cx, |input, cx| input.set_value(typed, window, cx));
            palette.rebuild(cx);
            palette.search_messages(cx);
        }
        palette
    });
    let input = palette.read(cx).input.clone();
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .w(px(WIDTH))
            .p_0()
            .margin_top(window.viewport_size().height / 10.)
            .close_button(false)
            .child(palette.clone())
    });
    input.update(cx, |input, cx| input.focus(window, cx));
}

#[derive(Clone, Copy)]
enum Line {
    Label(&'static str),
    /// Group and place in it.
    Item(usize, usize),
}

/// What the items are made from, held so a redraw does not read it again.
#[derive(Default)]
struct Data {
    sources: Sources,
    shell: Option<Arc<ShellState>>,
    config: Option<Arc<Value>>,
    can_operate: bool,
    connected: bool,
    without_project: bool,
}

/// A search of the messages that is under way, or that failed.
#[derive(Default)]
struct MessageSearch {
    _task: Option<Task<()>>,
    /// The environments that have not answered.
    waiting: usize,
    answered: bool,
    failed: bool,
}

pub struct Palette {
    theme: Theme,
    route: Route,
    input: Entity<InputState>,
    data: Data,
    /// Recorded data keeps its own time and is never replaced by the server's.
    fixed: Option<(i64, String, Option<String>)>,
    page: Page,
    unfolded: Unfolded,
    conversations: Vec<Conversation>,
    themes: Themes,
    profiles: Vec<Value>,
    profile_watch: Option<StreamWatch>,
    /// To what is written and not sent.
    links: (Option<String>, Option<String>),
    groups: Vec<Group>,
    lines: Vec<Line>,
    /// The chosen item, counted over all groups.
    highlighted: usize,
    list: ListState,
    /// The last query the server searched the messages for, with what it found.
    messages: Option<(String, Vec<Value>)>,
    search: MessageSearch,
    recent: recent::RecentSearches,
    _subscriptions: Vec<Subscription>,
}

fn thread_of(route: &Route) -> Option<&str> {
    let mut segments = route.pathname().split('/').skip(1);
    match (segments.next(), segments.next(), segments.next()) {
        (Some(environment), Some(thread), None)
            if route.is_chat_pathname() && environment != "draft" && !thread.is_empty() =>
        {
            Some(thread)
        }
        _ => None,
    }
}

/// The part of the typed text that messages are searched for.
fn message_query(typed: &str) -> String {
    let cut: String = typed.trim().chars().take(MAX_QUERY).collect();
    cut.trim().to_owned()
}

impl Palette {
    fn empty(theme: Theme, route: Route, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = input_state(window, cx, strings::PLACEHOLDER);
        let typed = cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.highlighted = 0;
                this.unfolded.conversations = false;
                this.rebuild(cx);
                this.search_messages(cx);
            }
        });
        Self {
            theme,
            route,
            input,
            data: Data::default(),
            fixed: None,
            page: Page::Root,
            unfolded: Unfolded::default(),
            conversations: Vec::new(),
            themes: Themes::default(),
            profiles: Vec::new(),
            profile_watch: None,
            links: (None, None),
            groups: Vec::new(),
            lines: Vec::new(),
            highlighted: 0,
            list: ListState::new(0, ListAlignment::Top, px(200.)),
            messages: None,
            search: MessageSearch::default(),
            recent: recent::RecentSearches::read(cx),
            _subscriptions: vec![typed],
        }
    }

    pub fn new(theme: Theme, route: Route, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::empty(theme, route, window, cx);
        let live = cx.observe_global::<Live>(|this, cx| {
            if this.read_live(cx) {
                this.rebuild(cx);
            }
        });
        this._subscriptions.push(live);
        if let Some(teams) = Teams::running(cx) {
            let changed = cx.subscribe(&teams, |this, _, event: &TeamEvent, cx| {
                if matches!(event, TeamEvent::Changed { .. }) {
                    this.read_teams(cx);
                    this.rebuild(cx);
                }
            });
            this._subscriptions.push(changed);
        }
        this.themes = Themes::read(cx);
        this.links = match (thread_of(&this.route), this.route.pathname()) {
            (Some(thread), _) => prompt_links(thread, window, cx),
            (None, "/" | "/new") => prompt_links("", window, cx),
            _ => (None, None),
        };
        this.read_teams(cx);
        this.watch_profiles(cx);
        this.read_live(cx);
        this.rebuild(cx);
        this
    }

    /// The recorded palette, for pictures and tests.
    pub fn recorded(
        theme: Theme,
        typed: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let recorded: Value =
            serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
        let rows = |name: &str| -> Arc<Vec<Row>> {
            let rows = recorded.get(name).and_then(Value::as_array);
            Arc::new(rows.into_iter().flatten().cloned().map(Row::from).collect())
        };
        let text = |name: &str| recorded.get(name).and_then(Value::as_str);
        let mut this = Self::empty(theme, Route::parse("/"), window, cx);
        this.data = Data {
            sources: Sources::default(),
            shell: Some(Arc::new(ShellState {
                snapshot: Some(ortres_client::store::ShellSnapshot {
                    projects: rows("projects"),
                    threads: rows("threads"),
                    ..Default::default()
                }),
                status: ShellStatus::Live,
                error: None,
            })),
            config: Some(Arc::new(json!({
                "environment": { "capabilities": { "issues": true, "projectOrganization": true } }
            }))),
            can_operate: true,
            connected: true,
            without_project: false,
        };
        this.fixed = Some((
            recorded
                .get("nowMs")
                .and_then(Value::as_i64)
                .unwrap_or_default(),
            text("environmentId").unwrap_or_default().to_owned(),
            text("openThread").map(str::to_owned),
        ));
        this.input.update(cx, |input, cx| {
            input.set_value(typed.to_owned(), window, cx)
        });
        this.rebuild(cx);
        this
    }

    fn read_teams(&mut self, cx: &App) {
        let teams = Teams::running(cx);
        let documents = teams.map(|teams| teams.read(cx).documents());
        self.conversations = found::conversations(&documents.unwrap_or_default());
    }

    fn watch_profiles(&mut self, cx: &mut Context<Self>) {
        live::run(
            cx,
            |data| async move { data.watch_agent_profiles(None).await },
            |this: &mut Self, watch, cx| {
                this.profile_watch = watch.ok();
                // The stream does not tell when its first value came.
                cx.spawn(async move |this, cx| {
                    for _ in 0..40 {
                        let has_come = this.update(cx, Self::read_profiles);
                        if has_come.unwrap_or(true) {
                            return;
                        }
                        cx.background_executor().timer(PROFILE_WAIT).await;
                    }
                })
                .detach();
            },
        );
    }

    /// Whether the server has said which agent profiles there are.
    fn read_profiles(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(watch) = &self.profile_watch else {
            return true;
        };
        let Some(latest) = watch.latest() else {
            return false;
        };
        let profiles = latest["profiles"].as_array().into_iter().flatten();
        self.profiles = profiles
            .filter(|profile| profile["archivedAt"].is_null())
            .cloned()
            .collect();
        self.rebuild(cx);
        true
    }

    /// Takes what the server says now. `false` when nothing shown here changed.
    fn read_live(&mut self, cx: &App) -> bool {
        let live = Live::get(cx);
        // The rows of every environment; the settings are those of the page's own.
        let mut sources = std::mem::take(&mut self.data.sources);
        let environments = live.map(Live::environments).unwrap_or_default();
        let without_project = no_projects::scratch(&environments).is_some();
        let moved = sources.update(environments);
        let shell = if moved {
            sources.shell()
        } else {
            self.data.shell.clone()
        };
        let data = Data {
            sources,
            shell,
            config: live.and_then(Live::server_config),
            can_operate: holds(cx, ORCHESTRATION_OPERATE),
            connected: matches!(
                live.and_then(Live::connection),
                Some(ortres_client::connection::ConnectionStatus::Connected)
            ),
            without_project,
        };
        let same = |a: &Option<Arc<Value>>, b: &Option<Arc<Value>>| match (a, b) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        let unchanged = same(&self.data.config, &data.config)
            && self.data.can_operate == data.can_operate
            && self.data.connected == data.connected
            && self.data.without_project == data.without_project
            && match (&self.data.shell, &data.shell) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (a, b) => a.is_none() && b.is_none(),
            };
        self.data = data;
        !unchanged
    }

    fn build(&self, typed: &str) -> Vec<Group> {
        self.with_source(|source| {
            let mut groups = items::groups(source, self.page, typed, self.unfolded);
            if self.page == Page::Root
                && typed.trim().is_empty()
                && !self.recent.entries().is_empty()
            {
                groups.insert(0, items::recent_searches(self.recent.entries()));
            }
            if let Some((query, matches)) = &self.messages
                && self.page == Page::Root
                && *query == message_query(typed)
            {
                let found = items::message_group(source, query, matches, &groups);
                groups.extend(found);
            }
            groups
        })
    }

    fn with_source<T>(&self, read: impl FnOnce(Source<'_>) -> T) -> T {
        let snapshot = self
            .data
            .shell
            .as_ref()
            .and_then(|shell| shell.snapshot.as_ref());
        let config = self.data.config.as_deref();
        let held = |pointer: &str| config.and_then(|config| config.pointer(pointer));
        let capable = |name: &str| {
            held(&format!("/environment/capabilities/{name}")) == Some(&Value::Bool(true))
        };
        let (now_ms, environment_id, open_thread) = match &self.fixed {
            Some((now, environment, thread)) => (*now, environment.as_str(), thread.as_deref()),
            None => (
                now_ms(),
                held("/environment/environmentId")
                    .and_then(Value::as_str)
                    .unwrap_or("local"),
                thread_of(&self.route),
            ),
        };
        let source = Source {
            projects: snapshot.map_or(&[], |snapshot| snapshot.projects.as_slice()),
            threads: snapshot.map_or(&[], |snapshot| snapshot.threads.as_slice()),
            environment_id,
            open_thread,
            scratch_root: held("/scratchWorkspaceRoot").and_then(Value::as_str),
            issues: capable("issues"),
            workflows: held("/settings/workflowsEnabled") == Some(&Value::Bool(true)),
            thread_find: held("/threadFind") == Some(&Value::Bool(true)),
            can_pin: capable("projectOrganization") && self.data.can_operate,
            now_ms,
            sources: self.fixed.is_none().then_some(&self.data.sources),
            conversations: &self.conversations,
            themes: &self.themes,
            profiles: &self.profiles,
            settings: Availability::from_config(config),
            without_project: self.data.without_project,
            prompt_links: (self.links.0.as_deref(), self.links.1.as_deref()),
        };
        read(source)
    }

    /// Asks the server for matches in messages, once typing rests.
    fn search_messages(&mut self, cx: &mut Context<Self>) {
        let query = message_query(&self.input.read(cx).value());
        let is_word = query
            .split_whitespace()
            .any(|word| word.chars().count() >= 3);
        self.search = MessageSearch::default();
        if self.fixed.is_some() || self.page != Page::Root || !is_word {
            return;
        }
        self.search.waiting = 1;
        self.search._task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPING_REST).await;
            let _ = this.update(cx, |this, cx| {
                let payload = json!({ "query": query, "limit": 50 });
                // Every environment answers for itself; its matches join what is there.
                let mut environments: Vec<Option<String>> =
                    this.data.sources.ids().into_iter().map(Some).collect();
                if environments.is_empty() {
                    environments.push(None);
                }
                this.messages = None;
                this.search.waiting = environments.len();
                for environment in environments {
                    let (query, payload) = (query.clone(), payload.clone());
                    live::call_in(cx, environment, SEARCH_THREADS, payload, {
                        move |this: &mut Self, reply, cx| {
                            let matches = reply.ok().and_then(|mut reply| {
                                let matches = reply.get_mut("matches")?.take();
                                serde_json::from_value::<Vec<Value>>(matches).ok()
                            });
                            // An answer to a query typed over is dropped.
                            if message_query(&this.input.read(cx).value()) != query {
                                return;
                            }
                            this.search.waiting = this.search.waiting.saturating_sub(1);
                            let Some(matches) = matches else {
                                this.search.failed = true;
                                cx.notify();
                                return;
                            };
                            this.search.answered = true;
                            match &mut this.messages {
                                Some((asked, held)) if *asked == query => held.extend(matches),
                                _ => this.messages = Some((query, matches)),
                            }
                            this.rebuild(cx);
                        }
                    });
                }
            });
        }));
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let typed = self.input.read(cx).value();
        self.groups = self.build(&typed);
        self.lines = self
            .groups
            .iter()
            .enumerate()
            .flat_map(|(group, held)| {
                std::iter::once(Line::Label(held.label))
                    .chain((0..held.items.len()).map(move |item| Line::Item(group, item)))
            })
            .collect();
        self.highlighted = self.highlighted.min(self.count().saturating_sub(1));
        self.list.reset(self.lines.len());
        self.reveal();
        cx.notify();
    }

    fn count(&self) -> usize {
        self.groups.iter().map(|group| group.items.len()).sum()
    }

    fn item(&self, index: usize) -> Option<&Item> {
        self.groups.iter().flat_map(|group| &group.items).nth(index)
    }

    /// Where the item `(group, item)` stands among all items.
    fn index_of(&self, group: usize, item: usize) -> usize {
        self.groups
            .iter()
            .take(group)
            .map(|group| group.items.len())
            .sum::<usize>()
            + item
    }

    fn reveal(&self) {
        let line = self.lines.iter().position(|line| match line {
            Line::Label(_) => false,
            Line::Item(group, item) => self.index_of(*group, *item) == self.highlighted,
        });
        // The first item brings its group's label with it.
        match line {
            Some(0 | 1) => self.list.scroll_to_reveal_item(0),
            Some(line) => self.list.scroll_to_reveal_item(line),
            None => {}
        }
    }

    /// Moves the highlight, around both ends.
    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let count = self.count();
        if count == 0 {
            return;
        }
        let step = if down { 1 } else { count - 1 };
        self.highlighted = (self.highlighted + step) % count;
        self.reveal();
        cx.notify();
    }

    fn show_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        self.highlighted = 0;
        let placeholder = match page {
            Page::Root => strings::PLACEHOLDER,
            _ => strings::SEARCH,
        };
        self.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        self.rebuild(cx);
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(run) = self.item(index).map(|item| item.run.clone()) {
            self.run(run, window, cx);
        }
    }

    fn run(&mut self, run: Run, window: &mut Window, cx: &mut Context<Self>) {
        match run {
            Run::OpenPage(page) => self.show_page(page, window, cx),
            Run::ToggleActions => {
                self.unfolded.actions = !self.unfolded.actions;
                self.rebuild(cx);
            }
            Run::ShowAll => {
                self.unfolded.conversations = true;
                self.rebuild(cx);
            }
            Run::OpenThread {
                path,
                thread,
                updated_at,
            } => {
                self.tell_pick(&thread, updated_at, cx);
                window.close_dialog(cx);
                crate::shell::navigate(path, cx);
            }
            Run::OpenConversation { project, path } => {
                window.close_dialog(cx);
                let workspace = Workspace::shared(cx);
                workspace.update(cx, |it, cx| it.select_project(&project, cx));
                crate::shell::navigate(path, cx);
            }
            Run::WithoutProject => {
                window.close_dialog(cx);
                crate::shell::start_without_project(window, cx);
            }
            Run::AsProfile {
                path,
                project,
                profile,
            } => {
                window.close_dialog(cx);
                crate::shell::navigate(path, cx);
                // After the page has changed, so that the box of the old one does not take it.
                cx.defer(move |cx| profile::ask(project, profile, cx));
            }
            Run::Theme(id) => {
                let library = Library::read(cx);
                let changes = match id.as_deref().and_then(|id| library.find(id)) {
                    Some(theme) => library.choose_card(theme),
                    None => library.choose_standard(),
                };
                if themes::save(&changes, cx).is_err() {
                    let note = Notification::error(strings::THEME_SAVE_FAILED);
                    window.push_notification(note, cx);
                }
                window.close_dialog(cx);
            }
            Run::Look(look) => {
                choose_look(look, window, cx);
                window.close_dialog(cx);
            }
            Run::ThemeEditor => {
                window.close_dialog(cx);
                window.defer(cx, themes::toggle_editor);
            }
            Run::Reload => {
                window.close_dialog(cx);
                crate::shell::perform(crate::shell::titlebar::MenuAction::Reload, cx);
            }
            Run::RestartSession {
                thread,
                instance,
                folder,
            } => {
                self.restart_session(thread, instance, folder, window, cx);
                window.close_dialog(cx);
            }
            Run::LinkPullRequest { thread, identity } => {
                window.close_dialog(cx);
                window.defer(cx, move |window, cx| {
                    open_link_dialog(thread, identity, window, cx);
                });
            }
            Run::LinkedItems => {
                window.close_dialog(cx);
                let event = ThreadEvent::OpenPanel(PanelTab::Related);
                crate::shell::tell_thread(event, window, cx);
            }
            Run::Command(command) => {
                window.close_dialog(cx);
                crate::shell::tell_thread(ThreadEvent::Command(command), window, cx);
            }
            Run::Navigate(path) => {
                window.close_dialog(cx);
                crate::shell::navigate(path, cx);
            }
            Run::ParallelWorktrees => {
                let route = self.route.clone();
                window.close_dialog(cx);
                // After the palette has given the focus back, or it would take it again.
                window.defer(cx, move |window, cx| {
                    let context = cx.new(|cx| ThreadContext::new(&route, cx));
                    context.update(cx, |context, cx| {
                        ParallelWorktrees::open(context, window, cx)
                    });
                });
            }
            Run::Copy { text, done } => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                window.close_dialog(cx);
                window.push_notification(Notification::success(done), cx);
            }
            Run::FindInThread => {
                window.close_dialog(cx);
                crate::shell::tell_thread(ThreadEvent::Find, window, cx);
            }
            Run::FindMessage {
                path,
                thread,
                updated_at,
                query,
                entry,
            } => {
                self.tell_pick(&thread, updated_at, cx);
                window.close_dialog(cx);
                // After the palette has given the focus back, or it would take it again.
                window.defer(cx, move |_, cx| {
                    find::ask(thread, query, entry, cx);
                    crate::shell::navigate(path, cx);
                });
            }
            Run::OpenChanges => {
                window.close_dialog(cx);
                let event = ThreadEvent::OpenPanel(PanelTab::Changes);
                crate::shell::tell_thread(event, window, cx);
            }
            Run::RecentSearch(query) => {
                self.input.update(cx, |input, cx| {
                    input.set_value(query, window, cx);
                    input.focus(window, cx);
                });
                self.highlighted = 0;
                self.rebuild(cx);
                self.search_messages(cx);
            }
            Run::ClearRecentSearches => {
                self.recent.clear();
                self.recent.save(cx);
                self.highlighted = 0;
                self.rebuild(cx);
            }
            Run::Search(mode) => {
                let typed = self.input.read(cx).value().to_string();
                cx.set_global(Left(typed));
                window.close_dialog(cx);
                crate::shell::open_search(mode, window, cx);
            }
            Run::Plugins => {
                window.close_dialog(cx);
                window.defer(cx, crate::screens::plugins::open);
            }
            Run::AddProject(start) => {
                window.close_dialog(cx);
                window.defer(cx, move |window, cx| add_project::open(start, window, cx));
            }
            Run::Pin { project_id, pinned } => {
                self.pin(project_id, pinned, window, cx);
                window.close_dialog(cx);
            }
        }
    }

    /// Tells the server that a search led to the thread, so that it ranks first for the same words.
    fn tell_pick(&mut self, thread: &str, updated_at: Option<String>, cx: &mut Context<Self>) {
        let typed = self.input.read(cx).value().to_owned();
        let query = picked_query(&typed);
        if self.page == Page::Root
            && !query.is_empty()
            && !typed.trim_start().starts_with('>')
            && thread_of(&self.route) != Some(thread)
            && self.recent.remember(&query)
        {
            self.recent.save(cx);
        }
        let Some(updated_at) = updated_at else {
            return;
        };
        if self.page != Page::Root
            || query.is_empty()
            || typed.trim_start().starts_with('>')
            || thread_of(&self.route) == Some(thread)
            || !visits::claim(thread, cx)
        {
            return;
        }
        let environment = self.data.sources.environment_of(thread).map(str::to_owned);
        let command = json!({
            "type": "thread.visit",
            "threadId": thread,
            "visitedAt": updated_at,
            "opened": true,
            "searchQuery": query,
        });
        dispatch_in(cx, environment, command, |_: &mut Self, _, _| {});
    }

    fn restart_session(
        &self,
        thread: String,
        instance: Option<String>,
        folder: Option<String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let handle = window.window_handle();
        let environment = self.data.sources.environment_of(&thread);
        let environment = environment.map(str::to_owned);
        // The palette closes at once; holding it keeps the next step from being dropped.
        let palette = cx.entity();
        detach_sessions_in(cx, environment.clone(), thread, move |_: &mut Self, cx| {
            let note = Notification::info(strings::SESSION_RESTARTS_DETAIL)
                .title(strings::SESSION_RESTARTS);
            notify(handle, note, cx);
            let Some(instance) = instance else { return };
            let mut payload = json!({ "instanceId": instance, "fresh": true });
            if let Some(folder) = folder {
                payload["cwd"] = folder.into();
            }
            // Reads the skills and commands again that the new session will have.
            let method = "server.refreshProviders";
            live::call_in(
                cx,
                environment,
                method,
                payload,
                move |_: &mut Self, _, _| {
                    drop(palette);
                },
            );
        });
    }

    fn pin(&self, project_id: String, pinned: bool, window: &Window, cx: &mut Context<Self>) {
        let handle = window.window_handle();
        let command = json!({
            "type": "project.update",
            "commandId": new_id(),
            "projectId": project_id.clone(),
            "pinned": pinned,
        });
        // The palette closes at once; holding it keeps the answer from being dropped.
        let palette = cx.entity();
        let environment = self.data.sources.environment_of(&project_id);
        let environment = environment.map(str::to_owned);
        let method = "projects.mutate";
        crate::live::call_in(
            cx,
            environment,
            method,
            command,
            move |_: &mut Self, answer, cx| {
                drop(palette);
                if let Err(error) = answer {
                    let title = if pinned {
                        strings::FAILED_PIN_PROJECT
                    } else {
                        strings::FAILED_UNPIN_PROJECT
                    };
                    notify_failure(handle, title, &error, cx);
                }
            },
        );
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let held = event.keystroke.modifiers;
        let modifiers = ModifierState {
            control: held.control,
            alt: held.alt,
            shift: held.shift,
            platform: held.platform,
        };
        let keymap = shortcuts::keymap(cx);
        let context = ShortcutContext {
            is_desktop: true,
            ..ShortcutContext::default()
        };
        let mac = cfg!(target_os = "macos");
        let command = keymap.command_for(&event.keystroke.key, modifiers, context, mac);
        let Some(command) = command else { return };
        if command == "commandPalette.toggle" {
            cx.stop_propagation();
            window.close_dialog(cx);
            return;
        }
        if command == "thread.copyReference"
            && let Some(run) = self
                .item(self.highlighted)
                .and_then(items::Source::highlighted_thread_copy)
        {
            cx.stop_propagation();
            self.run(run, window, cx);
            return;
        }
        let pin = self
            .item(self.highlighted)
            .and_then(|item| item.pin.clone());
        if let Some((project, pinned)) = pin.filter(|_| command == "thread.pin") {
            cx.stop_propagation();
            self.pin(project, !pinned, window, cx);
            return;
        }
        // The keys of a row, listed or not, do what the row does.
        let with_keys = |groups: &[Group]| {
            let mut items = groups.iter().flat_map(|group| &group.items);
            let item = items.find(|item| item.shortcut == Some(command));
            item.map(|item| item.run.clone())
        };
        let run = with_keys(&self.groups).or_else(|| {
            let actions = self
                .with_source(|source| items::groups(source, Page::Root, ">", Unfolded::default()));
            with_keys(&actions)
        });
        if let Some(run) = run {
            cx.stop_propagation();
            self.run(run, window, cx);
        }
    }

    fn draw_line(&mut self, index: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = &self.theme;
        match self.lines.get(index) {
            Some(Line::Label(label)) => div()
                .w_full()
                .h(px(LABEL_HEIGHT))
                .px_2()
                .flex()
                .items_center()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.colors.muted_foreground)
                .child(*label)
                .into_any_element(),
            Some(&Line::Item(group, item)) => {
                let at = self.index_of(group, item);
                let Some(entry) = self.groups.get(group).and_then(|held| held.items.get(item))
                else {
                    return Empty.into_any_element();
                };
                self.draw_item(at, entry, cx)
            }
            None => Empty.into_any_element(),
        }
    }

    fn draw_item(&self, index: usize, item: &Item, cx: &mut Context<Self>) -> AnyElement {
        let theme = &self.theme;
        let highlighted = index == self.highlighted;
        let height = row_height(item);
        let muted = theme.colors.muted_foreground;
        let shortcut = item
            .shortcut
            .and_then(|command| shortcuts::label(command, cx));
        h_flex()
            .id(SharedString::from(item.value.clone()))
            .role(Role::ListBoxOption)
            .aria_label(item.title.clone())
            .aria_selected(highlighted)
            .w_full()
            .h(px(height))
            .px_2()
            .gap_2()
            .rounded(theme.sizes.radius_md)
            .cursor_pointer()
            .when(highlighted, |row| {
                row.bg(theme.colors.accent)
                    .text_color(theme.colors.accent_foreground)
            })
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.highlighted != index {
                    this.highlighted = index;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, window, cx| this.activate(index, window, cx)))
            .child(self.draw_face(item))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .text_sm()
                                    .truncate()
                                    .child(item.title.clone()),
                            )
                            .children(item.context.clone().map(|context| {
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(muted)
                                    .truncate()
                                    .child(context)
                            })),
                    )
                    .children(item.excerpt.as_ref().map(|excerpt| {
                        div()
                            .text_xs()
                            .text_color(muted)
                            .truncate()
                            .child(excerpt_text(excerpt, theme))
                    }))
                    .children(item.description.clone().map(|description| {
                        div()
                            .text_xs()
                            .text_color(muted)
                            .truncate()
                            .child(description)
                    })),
            )
            .children(item.status.clone().map(|(label, tone)| {
                let color = tone.color(theme);
                h_flex()
                    .flex_shrink_0()
                    .gap_1()
                    .text_xs()
                    .text_color(color)
                    .child(div().size_1p5().rounded_full().bg(color))
                    .child(label)
            }))
            .children(item.tail.clone().map(|tail| {
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(muted)
                    .child(tail)
            }))
            .children(item.pin.clone().map(|(project, pinned)| {
                let (label, icon) = if pinned {
                    (strings::UNPIN, IconName::PinOff)
                } else {
                    (strings::PIN, IconName::Pin)
                };
                let label = label.replace("{name}", &item.title);
                div()
                    .when(!highlighted && !pinned, |it| it.invisible())
                    .child(
                        IconButton::new(SharedString::from(format!("pin-{project}")), icon)
                            .label(label.clone())
                            .tooltip(label)
                            .variant(ButtonVariant::GhostMuted)
                            .size(ButtonSize::IconXs)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.pin(project.clone(), !pinned, window, cx);
                            })),
                    )
            }))
            .children(item.time.clone().map(|time| {
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(muted)
                    .child(time)
            }))
            .children(shortcut.filter(|keys| !keys.is_empty()).map(|keys| {
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(theme.colors.secondary_label)
                    .child(keys)
            }))
            .when(matches!(item.run, Run::OpenPage(_)), |row| {
                row.child(
                    Icon::new(IconName::ChevronRight)
                        .size_4()
                        .flex_shrink_0()
                        .text_color(theme.colors.icon_muted),
                )
            })
            .into_any_element()
    }

    fn draw_face(&self, item: &Item) -> AnyElement {
        let theme = &self.theme;
        let emoji = match &item.face {
            Some(Face::Agent { color, avatar: own }) => {
                let own = own.as_deref();
                return avatar(&item.title, color, own, AvatarSize::Xs, false, theme);
            }
            Some(Face::Emoji(emoji)) => Some(emoji.clone()),
            None => None,
        };
        let icon = div().size_4().flex().items_center().justify_center();
        match emoji {
            Some(emoji) => icon.flex_shrink_0().text_sm().child(emoji),
            None => icon.flex_shrink_0().child(
                Icon::new(item.icon)
                    .size_4()
                    .text_color(theme.colors.icon_muted),
            ),
        }
        .into_any_element()
    }

    /// What the search of the messages is doing, under the rows.
    fn message_status(&self) -> Option<AnyElement> {
        let row = h_flex()
            .px_4()
            .pb_2()
            .gap_2()
            .text_xs()
            .text_color(self.theme.colors.muted_foreground);
        if self.search.waiting > 0 {
            let spinner = Spinner::new("palette-messages");
            let row = row.child(spinner).child(strings::SEARCHING_MESSAGES);
            return Some(row.into_any_element());
        }
        let failed = self.search.failed && !self.search.answered;
        failed.then(|| row.child(strings::MESSAGE_SEARCH_FAILED).into_any_element())
    }

    /// The height of the rows, up to what the panel has room for.
    fn list_height(&self, window: &Window) -> Pixels {
        let rows: f32 = self
            .lines
            .iter()
            .map(|line| match line {
                Line::Label(_) => LABEL_HEIGHT,
                Line::Item(group, item) => {
                    let group = self.groups.get(*group);
                    let item = group.and_then(|group| group.items.get(*item));
                    item.map_or(ROW_HEIGHT, row_height)
                }
            })
            .sum();
        // The field, the footer and the space above the dialog take the rest of the window.
        let room = window.viewport_size().height * 0.9 - px(120.);
        px(rows).min(px(LIST_HEIGHT)).min(room.max(px(ROW_HEIGHT)))
    }

    /// Why there is nothing from the server yet, if so.
    fn status(&self) -> Option<AnyElement> {
        let shell = self.data.shell.as_ref();
        if shell.is_some_and(|shell| shell.snapshot.is_some()) {
            return None;
        }
        let error = shell.and_then(|shell| shell.error.clone());
        let row = h_flex()
            .px_4()
            .py_2()
            .gap_2()
            .text_sm()
            .text_color(self.theme.colors.muted_foreground);
        Some(match error {
            Some(error) => row
                .child(div().flex_1().min_w_0().child(error))
                .into_any_element(),
            None if self.data.connected => row
                .child(Spinner::new("palette-loading"))
                .child(strings::LOADING)
                .into_any_element(),
            None => row.child(strings::NOT_CONNECTED).into_any_element(),
        })
    }

    fn footer(&self) -> impl IntoElement {
        let theme = &self.theme;
        let key = |text: &'static str| {
            div()
                .px_1p5()
                .min_w_5()
                .h_5()
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme.sizes.radius_sm)
                .bg(theme.colors.muted)
                .text_xs()
                .child(text)
        };
        let hint = |keys: Vec<AnyElement>, label: &'static str| {
            h_flex().gap_1p5().children(keys).child(label)
        };
        let arrow = |icon| {
            div()
                .size_5()
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme.sizes.radius_sm)
                .bg(theme.colors.muted)
                .child(Icon::new(icon).size_3())
                .into_any_element()
        };
        h_flex()
            .px_4()
            .py_2p5()
            .gap_3()
            .border_t_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.foreground.opacity(0.025))
            .text_sm()
            .text_color(theme.colors.muted_foreground)
            .child(hint(
                vec![arrow(IconName::ArrowUp), arrow(IconName::ArrowDown)],
                strings::NAVIGATE,
            ))
            .child(hint(
                vec![key(strings::ENTER).into_any_element()],
                strings::SELECT,
            ))
            .when(self.page != Page::Root, |footer| {
                footer.child(hint(
                    vec![key(strings::BACKSPACE).into_any_element()],
                    strings::BACK,
                ))
            })
            .child(hint(
                vec![key(strings::ESCAPE).into_any_element()],
                strings::CLOSE,
            ))
    }
}

impl Render for Palette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let height = self.list_height(window);
        let actions_only = self.page == Page::Root && self.input.read(cx).value().starts_with('>');
        let leading = if self.page == Page::Root {
            div()
                .size_6()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    Icon::new(IconName::Search)
                        .size_4()
                        .text_color(theme.colors.icon_muted),
                )
                .into_any_element()
        } else {
            IconButton::new("palette-back", IconName::ArrowLeft)
                .label(strings::BACK)
                .on_click(cx.listener(|this, _, window, cx| this.show_page(Page::Root, window, cx)))
                .into_any_element()
        };
        v_flex()
            .id("command-palette")
            .aria_label(strings::COMMAND_PALETTE)
            .w_full()
            .text_color(theme.colors.popover_foreground)
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                cx.stop_propagation();
                this.step(false, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                this.step(true, cx);
            }))
            // Taken before the dialog can read it as its own confirmation.
            .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                cx.stop_propagation();
                this.activate(this.highlighted, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &Backspace, window, cx| {
                if this.page != Page::Root && this.input.read(cx).value().is_empty() {
                    cx.stop_propagation();
                    this.show_page(Page::Root, window, cx);
                }
            }))
            .on_key_down(cx.listener(Self::key_down))
            .child(
                h_flex()
                    .h_12()
                    .px_3()
                    .gap_1()
                    .border_b_1()
                    .border_color(theme.colors.border)
                    .child(leading)
                    .child(
                        div().flex_1().min_w_0().child(
                            InputField::new("command-palette-input", self.input.clone())
                                .borderless()
                                .aria_label(strings::COMMAND_PALETTE),
                        ),
                    ),
            )
            .children(self.status())
            .child(if self.lines.is_empty() {
                div()
                    .py_10()
                    .px_4()
                    .text_center()
                    .text_sm()
                    .text_color(theme.colors.muted_foreground)
                    .child(if actions_only {
                        strings::NO_MATCHING_ACTIONS
                    } else {
                        strings::NO_MATCHES
                    })
                    .into_any_element()
            } else {
                div()
                    .p(px(LIST_PADDING))
                    .child(
                        list(self.list.clone(), cx.processor(Self::draw_line))
                            .w_full()
                            .h(height)
                            .min_h(crate::ui::LEAST_LIST_HEIGHT),
                    )
                    .into_any_element()
            })
            .children(self.message_status())
            .child(self.footer())
    }
}

fn row_height(item: &Item) -> f32 {
    if item.description.is_some() || item.excerpt.is_some() {
        TALL_ROW_HEIGHT
    } else {
        ROW_HEIGHT
    }
}

fn excerpt_text(excerpt: &Excerpt, theme: &Theme) -> StyledText {
    let mut text = String::new();
    if let Some(label) = &excerpt.label {
        text = format!("{label}: ");
    }
    let mut lit = Vec::new();
    for part in split_search_text(&excerpt.text, &excerpt.ranges) {
        let start = text.len();
        // A line break would end the row's one line.
        text.push_str(&part.text.replace(['\n', '\r'], " "));
        if part.highlighted {
            let style = HighlightStyle {
                color: Some(theme.colors.foreground),
                font_weight: Some(FontWeight::MEDIUM),
                ..HighlightStyle::default()
            };
            lit.push((start..text.len(), style));
        }
    }
    StyledText::new(text).with_highlights(lit)
}

fn choose_look(look: usize, window: &mut Window, cx: &mut App) -> bool {
    let library = Library::read(cx);
    let saved = themes::save(&library.choose_look(look), cx).is_ok();
    if !saved {
        let note = Notification::error(strings::THEME_SAVE_FAILED);
        window.push_notification(note, cx);
    }
    saved
}

/// Takes the next look, as the key for it does.
pub fn next_look(window: &mut Window, cx: &mut App) {
    let next = (Library::read(cx).look() + 1) % Library::LOOKS.len();
    if choose_look(next, window, cx) {
        let told = strings::APPEARANCE_NOW.replace("{appearance}", Library::LOOKS[next]);
        window.push_notification(Notification::info(told), cx);
    }
}
