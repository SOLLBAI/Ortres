//! Command palette state and rules ported from `CommandPalette.logic.ts`.
//! Drawing will use `crate::theme` and `crate::ui` once the native app base lands.

pub mod strings;

use serde::{Deserialize, Serialize};

const VISIBLE_ROWS: usize = 50;
const RECENT_THREAD_LIMIT: usize = 12;
const SECONDARY_LIMIT: usize = 8;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Environment {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub platform: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub workspace_root: String,
    pub environment_id: String,
    #[serde(default)]
    pub scratch: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSummary {
    pub id: String,
    #[serde(default)]
    pub title: String,
    pub project_id: String,
    pub environment_id: String,
    #[serde(default)]
    pub archived_at: Option<String>,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Command {
    pub id: String,
    pub group: String,
    #[serde(default)]
    pub group_label: String,
    pub title: String,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BrowseEntry {
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub hidden: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Browse {
    pub path: String,
    #[serde(default)]
    pub entries: Vec<BrowseEntry>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Fixture {
    pub connection: String,
    #[serde(default)]
    pub can_use: bool,
    #[serde(default)]
    pub can_browse: bool,
    #[serde(default)]
    pub environments: Vec<Environment>,
    #[serde(default)]
    pub projects: Vec<Project>,
    #[serde(default)]
    pub threads: Vec<ThreadSummary>,
    #[serde(default)]
    pub commands: Vec<Command>,
    #[serde(default)]
    pub browse: Browse,
    #[serde(default)]
    pub themes: Vec<String>,
    #[serde(default)]
    pub selected_theme: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReturnContext {
    #[serde(default)]
    pub query: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OpenIntent {
    AddProject,
    NewThreadIn,
    ChangeTheme,
    Search { query: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    Command,
    Files,
    Content,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiState {
    pub open: bool,
    pub mode: Mode,
    #[serde(default)]
    pub open_intent: Option<OpenIntent>,
    pub session: u64,
    #[serde(default)]
    pub parent_search: Option<ReturnContext>,
    #[serde(default)]
    pub restored_search: Option<ReturnContext>,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            open: false,
            mode: Mode::Command,
            open_intent: None,
            session: 0,
            parent_search: None,
            restored_search: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiAction {
    SetOpen(bool),
    ToggleMode(Mode),
    OpenSearch(String),
    OpenAddProject,
    OpenNewThreadIn,
    OpenChangeTheme,
    OpenChildSearch { mode: Mode, context: ReturnContext },
    BackToCommand,
}

pub fn reduce_ui_state(state: &UiState, action: UiAction) -> UiState {
    let open_with = |intent: OpenIntent| UiState {
        open: true,
        mode: Mode::Command,
        open_intent: Some(intent),
        session: state.session + 1,
        parent_search: None,
        restored_search: None,
    };
    match action {
        UiAction::SetOpen(true) => UiState {
            open: true,
            mode: Mode::Command,
            open_intent: state.open_intent.clone(),
            session: state.session,
            parent_search: state.parent_search.clone(),
            restored_search: state.restored_search.clone(),
        },
        UiAction::SetOpen(false) => UiState {
            open: false,
            mode: state.mode.clone(),
            open_intent: None,
            session: state.session,
            parent_search: state.parent_search.clone(),
            restored_search: state.restored_search.clone(),
        },
        UiAction::ToggleMode(mode) => {
            if state.open && state.mode == mode {
                UiState {
                    open: false,
                    mode,
                    open_intent: None,
                    session: state.session,
                    parent_search: None,
                    restored_search: None,
                }
            } else {
                UiState {
                    open: true,
                    mode,
                    open_intent: None,
                    session: state.session,
                    parent_search: None,
                    restored_search: None,
                }
            }
        }
        UiAction::OpenChildSearch { mode, context } => UiState {
            open: true,
            mode,
            open_intent: None,
            session: state.session,
            parent_search: Some(context),
            restored_search: state.restored_search.clone(),
        },
        UiAction::BackToCommand => {
            if state.open && state.mode != Mode::Command {
                UiState {
                    open: true,
                    mode: Mode::Command,
                    open_intent: None,
                    session: state.session,
                    parent_search: state.parent_search.clone(),
                    restored_search: state.parent_search.clone(),
                }
            } else {
                state.clone()
            }
        }
        UiAction::OpenSearch(query) => open_with(OpenIntent::Search { query }),
        UiAction::OpenAddProject => open_with(OpenIntent::AddProject),
        UiAction::OpenNewThreadIn => open_with(OpenIntent::NewThreadIn),
        UiAction::OpenChangeTheme => open_with(OpenIntent::ChangeTheme),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchView {
    pub initial_query: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchState {
    pub query: String,
    pub views: Vec<SearchStackEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchStackEntry {
    pub view: SearchView,
    pub parent_query: String,
}

pub fn reduce_search_query(state: &mut SearchState, query: String) {
    state.query = query;
}

pub fn reduce_search_push(state: &mut SearchState, view: SearchView) {
    let parent_query = std::mem::take(&mut state.query);
    state.query = view.initial_query.clone().unwrap_or_default();
    state.views.push(SearchStackEntry { view, parent_query });
}

pub fn reduce_search_back(state: &mut SearchState) {
    if let Some(parent) = state.views.pop() {
        state.query = parent.parent_query;
    }
}

pub fn reduce_search_reset(state: &mut SearchState, query: String) {
    state.query = query;
    state.views.clear();
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PaletteItem {
    pub value: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub group_label: String,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub secondary: bool,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub shortcut: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Label {
        key: String,
        label: String,
        first: bool,
    },
    Item {
        key: String,
        item: PaletteItem,
        item_index: Option<usize>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rows {
    pub rows: Vec<Row>,
    pub item_values: Vec<String>,
    pub row_index_by_item_index: Vec<usize>,
}

pub fn build_rows(groups: &[(String, String, Vec<PaletteItem>)]) -> Rows {
    let mut rows = Vec::new();
    let mut item_values = Vec::new();
    let mut row_index_by_item_index = Vec::new();
    for (group_value, group_label, items) in groups {
        if !group_label.is_empty() {
            rows.push(Row::Label {
                key: format!("group:{group_value}"),
                label: group_label.clone(),
                first: rows.is_empty(),
            });
        }
        for item in items {
            let item_index = if item.disabled {
                None
            } else {
                item_values.push(item.value.clone());
                row_index_by_item_index.push(rows.len());
                Some(item_values.len() - 1)
            };
            rows.push(Row::Item {
                key: format!("{group_value}:{}", item.value),
                item: item.clone(),
                item_index,
            });
        }
    }
    Rows {
        rows,
        item_values,
        row_index_by_item_index,
    }
}

pub fn find_highlighted<'a>(
    groups: &'a [(String, String, Vec<PaletteItem>)],
    value: Option<&str>,
) -> Option<&'a PaletteItem> {
    let value = value?;
    groups
        .iter()
        .flat_map(|(_, _, items)| items)
        .find(|item| item.value == value && !item.disabled)
}

pub fn get_mode(root: bool, browse: bool) -> &'static str {
    match (root, browse) {
        (true, false) => "root",
        (true, true) => "root-browse",
        (false, false) => "submenu",
        (false, true) => "submenu-browse",
    }
}

pub fn add_project_entry(options: &[String], default_environment_id: Option<&str>) -> &'static str {
    if options.is_empty() {
        "connect-environment"
    } else if options.len() > 1 || default_environment_id.is_none() {
        "choose-environment"
    } else {
        "choose-source"
    }
}

pub fn placeholder(mode: &Mode) -> &'static str {
    match mode {
        Mode::Command => strings::SEARCH_PLACEHOLDER,
        Mode::Files => strings::SEARCH_FILES_PLACEHOLDER,
        Mode::Content => strings::SEARCH_CONTENT_PLACEHOLDER,
    }
}

pub fn theme_items(selected: &str) -> Vec<PaletteItem> {
    [
        ("system", strings::SYSTEM),
        ("light", strings::LIGHT),
        ("dark", strings::DARK),
        ("oled", strings::OLED),
    ]
    .into_iter()
    .map(|(key, label)| PaletteItem {
        value: format!("theme:{key}"),
        title: label.to_owned(),
        description: (key == selected).then(|| strings::CHANGE_THEME.to_owned()),
        group: "themes".into(),
        group_label: strings::CHANGE_THEME.into(),
        keywords: vec!["theme".into(), key.into()],
        ..PaletteItem::default()
    })
    .collect()
}

pub fn filter_browse(entries: &[BrowseEntry], query: &str, show_hidden: bool) -> Vec<BrowseEntry> {
    let needle = query.trim().to_lowercase();
    entries
        .iter()
        .filter(|entry| show_hidden || !entry.hidden)
        .filter(|entry| needle.is_empty() || entry.name.to_lowercase().contains(&needle))
        .cloned()
        .collect()
}

pub fn append_browse_path(path: &str, segment: &str) -> String {
    if path.is_empty() || path == "/" {
        format!("{path}{segment}")
    } else {
        format!("{}/{}", path.trim_end_matches('/'), segment)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewState {
    Loading,
    Ready,
    Failed(String),
    Disconnected,
    NoPermission,
    Empty,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Callback {
    Run(String),
    OpenThread(String),
    SearchHost(String),
    LoadBrowse(String),
    ChangeTheme(String),
    AddProject(String),
    NewThreadIn(String),
    OpenSettings(String),
    Close,
}

pub trait Callbacks {
    fn dispatch(&mut self, callback: Callback);
}

#[derive(Clone, Debug)]
pub struct Screen {
    pub fixture: Fixture,
    pub ui: UiState,
    pub search: SearchState,
    pub environment: Option<String>,
    pub project: Option<String>,
    pub highlighted: Option<String>,
    pub show_hidden: bool,
    pub secondary_expanded: bool,
    pub visible_rows: usize,
    pub error: Option<String>,
    pub loading: bool,
}

impl Screen {
    pub fn new(fixture: Fixture) -> Self {
        let environment = fixture
            .environments
            .iter()
            .find(|e| e.connected)
            .or_else(|| fixture.environments.first())
            .map(|e| e.id.clone());
        let project = fixture.projects.first().map(|p| p.id.clone());
        Self {
            fixture,
            ui: UiState::default(),
            search: SearchState::default(),
            environment,
            project,
            highlighted: None,
            show_hidden: false,
            secondary_expanded: false,
            visible_rows: VISIBLE_ROWS,
            error: None,
            loading: false,
        }
    }

    pub fn is_open(&self) -> bool {
        self.ui.open
    }

    pub fn apply(&mut self, action: UiAction) {
        self.ui = reduce_ui_state(&self.ui, action);
        self.visible_rows = VISIBLE_ROWS;
    }

    pub fn open_search(&mut self, query: &str) {
        self.apply(UiAction::OpenSearch(query.to_owned()));
        self.search = SearchState {
            query: query.to_owned(),
            views: Vec::new(),
        };
    }

    pub fn set_query(&mut self, query: String) {
        reduce_search_query(&mut self.search, query);
        self.highlighted = None;
        self.visible_rows = VISIBLE_ROWS;
    }

    pub fn push_view(&mut self, view: SearchView) {
        reduce_search_push(&mut self.search, view);
        self.visible_rows = VISIBLE_ROWS;
    }

    pub fn back(&mut self) {
        reduce_search_back(&mut self.search);
    }

    pub fn reset_search(&mut self, query: String) {
        reduce_search_reset(&mut self.search, query);
    }

    pub fn view_state(&self) -> ViewState {
        if self.fixture.connection == "loading" || self.loading {
            return ViewState::Loading;
        }
        if self.fixture.connection == "disconnected" {
            return ViewState::Disconnected;
        }
        if !self.fixture.can_use {
            return ViewState::NoPermission;
        }
        if self.fixture.connection == "failed" {
            return ViewState::Failed(
                self.error
                    .clone()
                    .unwrap_or_else(|| strings::FAILED.to_owned()),
            );
        }
        if self.fixture.environments.is_empty() {
            return ViewState::Empty;
        }
        if let Some(id) = &self.environment
            && let Some(env) = self.fixture.environments.iter().find(|e| &e.id == id)
            && !env.connected
        {
            return ViewState::Disconnected;
        }
        ViewState::Ready
    }

    pub fn placeholder(&self) -> &'static str {
        placeholder(&self.ui.mode)
    }

    pub fn connected_environments(&self) -> Vec<Environment> {
        self.fixture
            .environments
            .iter()
            .filter(|e| e.connected)
            .cloned()
            .collect()
    }

    pub fn environment_label(&self, id: &str) -> String {
        self.fixture
            .environments
            .iter()
            .find(|e| e.id == id)
            .map(|e| e.label.clone())
            .unwrap_or_else(|| strings::REMOTE.to_owned())
    }

    pub fn can_browse(&self) -> bool {
        self.fixture.can_browse
            && self
                .environment
                .as_deref()
                .and_then(|id| self.fixture.environments.iter().find(|e| e.id == id))
                .is_some_and(|e| e.connected)
    }

    pub fn browse_rows(&self) -> Vec<BrowseEntry> {
        if !self.can_browse() {
            return Vec::new();
        }
        filter_browse(
            &self.fixture.browse.entries,
            &self.search.query,
            self.show_hidden,
        )
    }

    pub fn descend_browse(&mut self, segment: &str, callbacks: &mut dyn Callbacks) {
        if !self.can_browse() {
            return;
        }
        let path = append_browse_path(&self.fixture.browse.path, segment);
        self.fixture.browse.path = path.clone();
        self.search.query.clear();
        callbacks.dispatch(Callback::LoadBrowse(path));
    }

    pub fn root_groups(&self) -> Vec<(String, String, Vec<PaletteItem>)> {
        let mut groups: Vec<(String, String, Vec<PaletteItem>)> = Vec::new();
        let mut actions = Vec::new();
        for command in &self.fixture.commands {
            if command.group == "actions" && !command.disabled {
                actions.push(PaletteItem {
                    value: format!("command:{}", command.id),
                    title: command.title.clone(),
                    group: "actions".into(),
                    group_label: command.group_label.clone(),
                    keywords: command.keywords.clone(),
                    ..PaletteItem::default()
                });
            }
        }
        if !actions.is_empty() {
            groups.push(("actions".into(), strings::ACTIONS.into(), actions));
        }
        let projects: Vec<PaletteItem> = self
            .fixture
            .projects
            .iter()
            .map(|project| PaletteItem {
                value: format!("project:{}", project.id),
                title: project.title.clone(),
                description: Some(self.environment_label(&project.environment_id)),
                group: "projects".into(),
                group_label: strings::PROJECTS.into(),
                keywords: vec![
                    project.title.clone(),
                    project.workspace_root.clone(),
                    self.environment_label(&project.environment_id),
                ],
                ..PaletteItem::default()
            })
            .collect();
        if !projects.is_empty() {
            groups.push(("projects".into(), strings::PROJECTS.into(), projects));
        }
        let recent_threads: Vec<&ThreadSummary> = self
            .recent_threads()
            .into_iter()
            .take(RECENT_THREAD_LIMIT)
            .collect();
        let threads: Vec<PaletteItem> = recent_threads
            .into_iter()
            .map(|thread| PaletteItem {
                value: format!("thread:{}:{}", thread.environment_id, thread.id),
                title: if thread.title.is_empty() {
                    strings::UNTITLED_THREAD.into()
                } else {
                    thread.title.clone()
                },
                description: Some(
                    if thread.archived_at.is_some() {
                        strings::ARCHIVED_THREAD
                    } else {
                        strings::LINKED_THREAD
                    }
                    .into(),
                ),
                group: "threads".into(),
                group_label: strings::THREADS.into(),
                keywords: vec![thread.title.clone(), thread.id.clone()],
                ..PaletteItem::default()
            })
            .collect();
        if !threads.is_empty() {
            groups.push(("threads".into(), strings::THREADS.into(), threads));
        }
        groups
    }

    fn recent_threads(&self) -> Vec<&ThreadSummary> {
        let mut threads: Vec<&ThreadSummary> = self
            .fixture
            .threads
            .iter()
            .filter(|t| {
                Some(&t.environment_id) == self.environment.as_ref() || self.environment.is_none()
            })
            .collect();
        threads.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        threads
    }

    pub fn filtered_groups(&self) -> Vec<(String, String, Vec<PaletteItem>)> {
        let needle = self.search.query.trim().to_lowercase();
        let mut groups = self.root_groups();
        if needle.is_empty() {
            return groups;
        }
        let terms: Vec<&str> = needle.split_whitespace().collect();
        for (_, _, items) in groups.iter_mut() {
            items.retain(|item| {
                let haystack = format!(
                    "{} {} {} {}",
                    item.title,
                    item.description.clone().unwrap_or_default(),
                    item.keywords.join(" "),
                    item.value
                )
                .to_lowercase();
                terms.iter().all(|term| haystack.contains(term))
            });
        }
        groups.retain(|(_, _, items)| !items.is_empty());
        groups
    }

    pub fn rows(&self) -> Rows {
        build_rows(&self.filtered_groups())
    }

    pub fn visible_rows(&self) -> Vec<Row> {
        self.rows()
            .rows
            .into_iter()
            .take(self.visible_rows)
            .collect()
    }

    pub fn supermenu_themes(&self) -> Vec<PaletteItem> {
        theme_items(&self.fixture.selected_theme)
    }

    pub fn theme_groups(&self) -> Vec<(String, String, Vec<PaletteItem>)> {
        vec![(
            "themes".into(),
            strings::CHANGE_THEME.into(),
            self.supermenu_themes(),
        )]
    }

    pub fn highlight_next(&mut self, delta: isize) {
        let values = self.rows().item_values;
        if values.is_empty() {
            self.highlighted = None;
            return;
        }
        let current = self
            .highlighted
            .as_ref()
            .and_then(|value| values.iter().position(|v| v == value));
        let next = match (current, delta) {
            (Some(index), step) if step >= 0 => (index + step as usize) % values.len(),
            (Some(index), step) => {
                let back = (-step) as usize % values.len();
                (index + values.len() - back) % values.len()
            }
            (None, step) if step >= 0 => 0,
            (None, _) => values.len() - 1,
        };
        self.highlighted = Some(values[next].clone());
    }

    pub fn highlighted_item(&self) -> Option<PaletteItem> {
        find_highlighted(&self.filtered_groups(), self.highlighted.as_deref()).cloned()
    }

    pub fn activate_highlighted(&mut self, callbacks: &mut dyn Callbacks) {
        let Some(item) = self.highlighted_item() else {
            return;
        };
        self.activate(&item.value, callbacks);
    }

    pub fn activate(&mut self, value: &str, callbacks: &mut dyn Callbacks) {
        if let Some(id) = value.strip_prefix("thread:") {
            self.apply(UiAction::SetOpen(false));
            callbacks.dispatch(Callback::OpenThread(id.to_owned()));
        } else if let Some(id) = value.strip_prefix("command:") {
            match id {
                "add-project" => self.apply(UiAction::OpenAddProject),
                "new-thread-in" => self.apply(UiAction::OpenNewThreadIn),
                "change-theme" => self.apply(UiAction::OpenChangeTheme),
                _ => {
                    self.apply(UiAction::SetOpen(false));
                    callbacks.dispatch(Callback::Run(id.to_owned()));
                }
            }
        } else if let Some(theme) = value.strip_prefix("theme:") {
            self.fixture.selected_theme = theme.to_owned();
            self.apply(UiAction::SetOpen(false));
            callbacks.dispatch(Callback::ChangeTheme(theme.to_owned()));
        }
    }

    pub fn retry(&mut self, callbacks: &mut dyn Callbacks) {
        self.error = None;
        self.loading = false;
        callbacks.dispatch(Callback::SearchHost(self.search.query.clone()));
    }

    pub fn secondary_items(&self) -> Vec<PaletteItem> {
        let items = self
            .root_groups()
            .into_iter()
            .flat_map(|(_, _, items)| items)
            .filter(|item| item.secondary)
            .collect::<Vec<_>>();
        if self.secondary_expanded {
            items
        } else {
            items.into_iter().take(SECONDARY_LIMIT).collect()
        }
    }

    pub fn empty_copy(&self) -> Option<&'static str> {
        if self.view_state() != ViewState::Ready {
            return None;
        }
        if self
            .rows()
            .rows
            .iter()
            .all(|row| matches!(row, Row::Label { .. }))
        {
            return Some(match self.ui.mode {
                Mode::Command => strings::NO_MATCHING_COMMANDS,
                Mode::Files | Mode::Content => strings::NO_MATCHING_ACTIONS,
            });
        }
        None
    }

    pub fn can_add_project_label(&self, env_id: &str) -> String {
        format!(
            "{} — {}",
            strings::ADD_PROJECT,
            self.environment_label(env_id)
        )
    }
}

#[expect(
    clippy::expect_used,
    reason = "the recorded file is part of the program"
)]
pub fn load_fixture() -> Fixture {
    serde_json::from_str(include_str!("fixture.json")).expect("valid command palette fixture")
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "U5";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
mod tests;
