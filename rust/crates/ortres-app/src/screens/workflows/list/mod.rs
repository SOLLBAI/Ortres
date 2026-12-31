//! Workflows list, run view and definition editor. Rules ported from
//! `workflowPane.logic.ts` and `WorkflowDefinitionEditor.logic.ts`.
//! Rendering will use `crate::theme` and `crate::ui` once the native app base lands.

pub mod strings;

use serde::{Deserialize, Serialize};

const MOST_TABS: usize = 12;
const LONGEST: usize = 400;
const VISIBLE_RUNS: usize = 50;
const VISIBLE_FILES: usize = 30;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Environment {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub primary: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct File {
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub loads: bool,
    #[serde(default)]
    pub workflows: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Definition {
    pub id: String,
    pub name: String,
    pub file: String,
    #[serde(default)]
    pub question_kinds: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub kind: String,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    pub id: String,
    pub workflow_id: String,
    pub workflow_name: String,
    pub status: String,
    #[serde(default)]
    pub question: Option<Question>,
    #[serde(default)]
    pub started_at: String,
    #[serde(default)]
    pub skipped: usize,
    #[serde(default)]
    pub studios: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Editor {
    pub file: String,
    #[serde(default)]
    pub baseline: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub dirty: bool,
    #[serde(default)]
    pub saving: Option<String>,
    #[serde(default)]
    pub disk_source: String,
    #[serde(default)]
    pub stale: bool,
    #[serde(default)]
    pub failure: Option<String>,
    #[serde(default)]
    pub problems: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Reference {
    pub kind: String,
    pub key: String,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Fixture {
    pub connection: String,
    #[serde(default)]
    pub workflows_enabled: bool,
    #[serde(default)]
    pub can_edit: bool,
    #[serde(default)]
    pub environments: Vec<Environment>,
    #[serde(default)]
    pub files: Vec<File>,
    #[serde(default)]
    pub definitions: Vec<Definition>,
    #[serde(default)]
    pub runs: Vec<Run>,
    #[serde(default)]
    pub editor: Editor,
    #[serde(default)]
    pub references: Vec<Reference>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewState {
    Loading,
    Off,
    NoEnvironment,
    Disconnected,
    NoPermission,
    Failed(String),
    Ready,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorSaveState {
    SavedAndRunning,
    SavedNotRunning,
    Unsaved,
    ReadOnly,
    Saving,
    Offline,
    Failure(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PaneTab {
    Thread { thread: String, env: Option<String> },
    Reference { kind: String, key: String },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneState {
    #[serde(default)]
    pub pane: Vec<PaneTab>,
    #[serde(default)]
    pub tab: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiskChange {
    Follow,
    Stale,
    Ignore,
}

pub fn disk_change(source: &str, baseline: &str, dirty: bool, saving: Option<&str>) -> DiskChange {
    if let Some(saving) = saving {
        return if source == saving {
            DiskChange::Ignore
        } else {
            DiskChange::Stale
        };
    }
    if source == baseline {
        return DiskChange::Ignore;
    }
    if dirty {
        DiskChange::Stale
    } else {
        DiskChange::Follow
    }
}

pub fn stale_after_save<T: PartialEq>(now: Option<&T>, overwrote: Option<&T>) -> bool {
    now != overwrote
}

fn valid_text(value: &str) -> bool {
    !value.is_empty() && value.chars().count() <= LONGEST
}

fn same_tab(left: &PaneTab, right: &PaneTab) -> bool {
    match (left, right) {
        (PaneTab::Thread { thread: a, env: ea }, PaneTab::Thread { thread: b, env: eb }) => {
            a == b && ea == eb
        }
        (PaneTab::Reference { kind: k1, key: a }, PaneTab::Reference { kind: k2, key: b }) => {
            k1 == k2 && a == b
        }
        _ => false,
    }
}

pub fn active_pane_index(state: &PaneState) -> Option<usize> {
    if state.pane.is_empty() {
        return None;
    }
    match state.tab {
        Some(index) if index < state.pane.len() => Some(index),
        _ => Some(state.pane.len() - 1),
    }
}

pub fn active_pane_tab(state: &PaneState) -> Option<&PaneTab> {
    active_pane_index(state).and_then(|i| state.pane.get(i))
}

fn with_active(tabs: Vec<PaneTab>, active: usize) -> PaneState {
    if tabs.is_empty() {
        PaneState::default()
    } else if active == tabs.len() - 1 {
        PaneState {
            pane: tabs,
            tab: None,
        }
    } else {
        PaneState {
            pane: tabs,
            tab: Some(active),
        }
    }
}

pub fn read_workflow_pane(
    raw_pane: Vec<serde_json::Value>,
    raw_tab: serde_json::Value,
) -> PaneState {
    let mut tabs: Vec<PaneTab> = Vec::new();
    for raw in raw_pane {
        let Some(fields) = raw.as_object() else {
            continue;
        };
        let thread = fields
            .get("thread")
            .and_then(|v| v.as_str())
            .filter(|v| valid_text(v));
        let tab = if let Some(thread) = thread {
            let env = fields
                .get("env")
                .and_then(|v| v.as_str())
                .filter(|v| valid_text(v))
                .map(str::to_owned);
            PaneTab::Thread {
                thread: thread.to_owned(),
                env,
            }
        } else {
            match (
                fields
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .filter(|v| valid_text(v)),
                fields
                    .get("key")
                    .and_then(|v| v.as_str())
                    .filter(|v| valid_text(v)),
            ) {
                (Some(kind), Some(key)) => PaneTab::Reference {
                    kind: kind.to_owned(),
                    key: key.to_owned(),
                },
                _ => continue,
            }
        };
        if tabs.iter().any(|open| same_tab(open, &tab)) {
            continue;
        }
        tabs.push(tab);
        if tabs.len() == MOST_TABS {
            break;
        }
    }
    if tabs.is_empty() {
        return PaneState::default();
    }
    let requested = raw_tab
        .as_u64()
        .or_else(|| raw_tab.as_str().and_then(|s| s.parse::<u64>().ok()))
        .map(|v| v as usize);
    match requested {
        Some(index) if index + 1 < tabs.len() => PaneState {
            pane: tabs,
            tab: Some(index),
        },
        _ => PaneState {
            pane: tabs,
            tab: None,
        },
    }
}

pub fn open_pane_tab(state: &PaneState, tab: PaneTab) -> PaneState {
    if let Some(at) = state.pane.iter().position(|open| same_tab(open, &tab)) {
        return with_active(state.pane.clone(), at);
    }
    let mut next = state.pane.clone();
    next.push(tab);
    if next.len() > MOST_TABS {
        next.remove(0);
    }
    let last = next.len() - 1;
    with_active(next, last)
}

pub fn close_pane_tab(state: &PaneState, index: usize) -> PaneState {
    if index >= state.pane.len() {
        return state.clone();
    }
    let active = active_pane_index(state).unwrap_or(0);
    let rest: Vec<PaneTab> = state
        .pane
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != index)
        .map(|(_, t)| t.clone())
        .collect();
    let next_active = if active > index {
        active - 1
    } else {
        active.min(rest.len().saturating_sub(1))
    };
    with_active(rest, next_active)
}

pub fn toggle_pane_tab(state: &PaneState, tab: PaneTab) -> PaneState {
    if let (Some(active), Some(index)) = (active_pane_tab(state), active_pane_index(state))
        && same_tab(active, &tab)
    {
        return close_pane_tab(state, index);
    }
    open_pane_tab(state, tab)
}

pub trait Callbacks {
    fn select_environment(&mut self, id: String);
    fn select_run(&mut self, id: String);
    fn load_more_runs(&mut self, cursor: String);
    fn retry(&mut self);
    fn save_file(&mut self, file: String, source: String);
    fn load_disk(&mut self, file: String);
    fn create_file(&mut self, name: String);
    fn delete_file(&mut self, file: String);
    fn open_file(&mut self, file: String);
    fn open_reference(&mut self, kind: String, key: String);
    fn answer_question(&mut self, run: String, value: String);
    fn copy_path(&mut self, path: String);
}

#[derive(Clone, Debug)]
pub struct Screen {
    pub fixture: Fixture,
    pub environment: Option<String>,
    pub run_tab: String,
    pub workflow_filter: String,
    pub question_kind: String,
    pub run_search: String,
    pub show_skipped: bool,
    pub selected_run: Option<String>,
    pub selected_file: Option<String>,
    pub pane: PaneState,
    pub visible_runs: usize,
    pub visible_files: usize,
    pub can_read: bool,
    pub loading_more: bool,
    pub error: Option<String>,
}

impl Screen {
    pub fn new(fixture: Fixture) -> Self {
        let primary = fixture
            .environments
            .iter()
            .find(|e| e.primary && e.connected)
            .or_else(|| fixture.environments.iter().find(|e| e.connected))
            .map(|e| e.id.clone());
        let environment = primary.or_else(|| fixture.environments.first().map(|e| e.id.clone()));
        let selected_file = fixture.files.first().map(|f| f.path.clone());
        Self {
            fixture,
            environment,
            run_tab: "needs-you".into(),
            workflow_filter: String::new(),
            question_kind: String::new(),
            run_search: String::new(),
            show_skipped: false,
            selected_run: None,
            selected_file,
            pane: PaneState::default(),
            visible_runs: VISIBLE_RUNS,
            visible_files: VISIBLE_FILES,
            can_read: true,
            loading_more: false,
            error: None,
        }
    }

    pub fn view_state(&self) -> ViewState {
        if self.fixture.connection == "loading" {
            return ViewState::Loading;
        }
        if !self.fixture.workflows_enabled {
            return ViewState::Off;
        }
        if !self.can_read {
            return ViewState::NoPermission;
        }
        let Some(id) = &self.environment else {
            return ViewState::NoEnvironment;
        };
        let Some(env) = self.fixture.environments.iter().find(|e| &e.id == id) else {
            return ViewState::NoEnvironment;
        };
        if !env.connected {
            return ViewState::Disconnected;
        }
        if self.fixture.connection == "failed" {
            return ViewState::Failed(
                self.error
                    .clone()
                    .unwrap_or_else(|| strings::COULD_NOT_LOAD_RUNS.to_owned()),
            );
        }
        ViewState::Ready
    }

    pub fn choose_environment(&mut self, id: &str) {
        if self.fixture.environments.iter().any(|e| e.id == id) {
            self.environment = Some(id.to_owned());
            self.selected_run = None;
        }
    }

    pub fn run_tabs(&self) -> [(&'static str, &'static str); 3] {
        [
            ("needs-you", strings::NEEDS_YOU),
            ("running", strings::RUNNING),
            ("all", strings::ALL),
        ]
    }

    pub fn set_run_tab(&mut self, tab: &str) {
        if matches!(tab, "needs-you" | "running" | "all") {
            self.run_tab = tab.to_owned();
            self.visible_runs = VISIBLE_RUNS;
        }
    }

    pub fn workflow_choices(&self) -> Vec<(String, String)> {
        let mut choices = vec![(String::new(), strings::ALL_WORKFLOWS.to_owned())];
        for definition in &self.fixture.definitions {
            choices.push((definition.id.clone(), definition.name.clone()));
        }
        choices
    }

    pub fn question_kind_choices(&self) -> Vec<(String, String)> {
        let mut kinds: Vec<String> = Vec::new();
        for run in &self.fixture.runs {
            if let Some(question) = &run.question
                && !kinds.contains(&question.kind)
            {
                kinds.push(question.kind.clone());
            }
        }
        let mut choices = vec![(String::new(), strings::ALL_KINDS.to_owned())];
        choices.extend(kinds.into_iter().map(|k| (k.clone(), k)));
        choices
    }

    pub fn filtered_runs(&self) -> Vec<&Run> {
        let needle = self.run_search.trim().to_lowercase();
        self.fixture
            .runs
            .iter()
            .filter(|run| match self.run_tab.as_str() {
                "needs-you" => run.status == "needs-you",
                "running" => run.status == "running",
                _ => true,
            })
            .filter(|run| {
                self.workflow_filter.is_empty() || run.workflow_id == self.workflow_filter
            })
            .filter(|run| {
                self.question_kind.is_empty()
                    || run
                        .question
                        .as_ref()
                        .is_some_and(|q| q.kind == self.question_kind)
            })
            .filter(|run| {
                needle.is_empty()
                    || run.workflow_name.to_lowercase().contains(&needle)
                    || run.id.to_lowercase().contains(&needle)
                    || run.question.as_ref().is_some_and(|q| {
                        q.label
                            .as_ref()
                            .is_some_and(|l| l.to_lowercase().contains(&needle))
                    })
            })
            .collect()
    }

    pub fn visible_runs(&self) -> Vec<Run> {
        self.filtered_runs()
            .into_iter()
            .take(self.visible_runs)
            .cloned()
            .collect()
    }

    pub fn run_empty_copy(&self) -> Option<&'static str> {
        if matches!(self.view_state(), ViewState::Ready) && self.filtered_runs().is_empty() {
            return Some(match self.run_tab.as_str() {
                "needs-you" => strings::NOTHING_WAITS,
                "running" => strings::NOTHING_RUNNING,
                _ => strings::NO_RUNS_YET,
            });
        }
        None
    }

    pub fn hidden_skipped_count(&self) -> usize {
        if self.show_skipped {
            return 0;
        }
        self.visible_runs().iter().map(|r| r.skipped).sum()
    }

    pub fn select_run(&mut self, id: Option<String>) {
        self.selected_run = id;
    }

    pub fn select_file(&mut self, path: &str) {
        if self.fixture.files.iter().any(|f| f.path == path) {
            self.selected_file = Some(path.to_owned());
        }
    }

    pub fn editor_save_state(&self) -> EditorSaveState {
        if self.fixture.connection == "disconnected" || self.fixture.connection == "offline" {
            return EditorSaveState::Offline;
        }
        if !self.fixture.can_edit {
            return EditorSaveState::ReadOnly;
        }
        let editor = &self.fixture.editor;
        if editor.saving.is_some() {
            return EditorSaveState::Saving;
        }
        if editor.dirty {
            return EditorSaveState::Unsaved;
        }
        if editor.problems.is_empty() {
            EditorSaveState::SavedAndRunning
        } else {
            EditorSaveState::SavedNotRunning
        }
    }

    pub fn edit(&mut self, source: String) {
        self.fixture.editor.source = source;
        self.fixture.editor.dirty = self.fixture.editor.source != self.fixture.editor.baseline;
    }

    pub fn disk_changed(&mut self, source: String) -> DiskChange {
        let editor = &mut self.fixture.editor;
        let change = disk_change(
            &source,
            &editor.baseline,
            editor.dirty,
            editor.saving.as_deref(),
        );
        editor.disk_source = source;
        match change {
            DiskChange::Follow => {
                editor.baseline = editor.disk_source.clone();
                editor.source = editor.disk_source.clone();
                editor.dirty = false;
            }
            DiskChange::Stale => editor.stale = true,
            DiskChange::Ignore => {}
        }
        change
    }

    pub fn load_disk_overwrite(&mut self) {
        let editor = &mut self.fixture.editor;
        editor.baseline = editor.disk_source.clone();
        editor.source = editor.disk_source.clone();
        editor.dirty = false;
        editor.stale = false;
    }

    pub fn save_started(&mut self) -> Option<String> {
        if !self.fixture.can_edit || self.fixture.connection == "offline" {
            return None;
        }
        let editor = &mut self.fixture.editor;
        if editor.saving.is_some() {
            return None;
        }
        editor.saving = Some(editor.source.clone());
        Some(editor.file.clone())
    }

    pub fn save_completed(&mut self, ok: bool, failure: Option<String>) {
        let editor = &mut self.fixture.editor;
        let saved = editor.saving.take();
        if ok {
            if let Some(text) = saved {
                editor.baseline = text;
            }
            editor.dirty = editor.source != editor.baseline;
            editor.problems.clear();
            editor.failure = None;
            if editor.disk_source != editor.baseline
                && disk_change(&editor.disk_source, &editor.baseline, true, None)
                    == DiskChange::Stale
            {
                editor.stale = true;
            }
        } else {
            editor.failure = failure.or_else(|| Some(strings::ERROR.to_owned()));
        }
    }

    pub fn delete_prompt(file: &str) -> String {
        strings::DELETE_FILE.replace("{file}", file)
    }

    pub fn visible_files(&self) -> Vec<File> {
        self.fixture
            .files
            .iter()
            .take(self.visible_files)
            .cloned()
            .collect()
    }

    pub fn file_status(&self, file: &File) -> &'static str {
        if !file.loads {
            strings::DOES_NOT_LOAD
        } else if file.workflows.is_empty() {
            strings::DEFINES_NO_WORKFLOWS
        } else {
            ""
        }
    }

    pub fn reference_rows(&self) -> Vec<(String, String)> {
        self.fixture
            .references
            .iter()
            .map(|r| {
                (
                    r.label.clone().unwrap_or_else(|| r.key.clone()),
                    r.kind.clone(),
                )
            })
            .collect()
    }

    pub fn open_reference(&mut self, kind: &str, key: &str) {
        self.pane = open_pane_tab(
            &self.pane,
            PaneTab::Reference {
                kind: kind.to_owned(),
                key: key.to_owned(),
            },
        );
    }

    pub fn load_more_runs(&mut self, callbacks: &mut dyn Callbacks) {
        if self.loading_more {
            return;
        }
        if self.visible_runs < self.filtered_runs().len() {
            self.visible_runs += VISIBLE_RUNS;
            return;
        }
        if self.fixture.runs.len() > self.visible_runs {
            self.visible_runs += VISIBLE_RUNS;
            return;
        }
        self.loading_more = true;
        callbacks.load_more_runs(format!("after:{}", self.visible_runs));
    }

    pub fn refresh(&mut self, callbacks: &mut dyn Callbacks) {
        self.error = None;
        callbacks.retry();
    }
}

#[expect(
    clippy::expect_used,
    reason = "the recorded file is part of the program"
)]
pub fn load_fixture() -> Fixture {
    serde_json::from_str(include_str!("fixture.json")).expect("valid workflows fixture")
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "T8";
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
