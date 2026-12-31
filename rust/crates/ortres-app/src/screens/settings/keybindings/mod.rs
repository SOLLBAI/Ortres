//! Settings → Keybindings: search, record a shortcut, conflicts, conditions and reset.
//! Follows `KeybindingsSettings.tsx` and `KeybindingsSettings.logic.ts`. The server resolves
//! `keybindings.json` and keeps it; this page sends one rule at a time and shows the answer.
//! This app's own shortcuts (`shell::shortcuts`) are still the defaults.

mod defaults;
mod rules;
pub mod strings;
mod view;

pub use defaults::{COMMANDS, DEFAULTS};
pub use rules::*;
pub use view::KeybindingsScreen;

use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use super::connected::{ServerState, holds_scope, ready_config};
use crate::data::{ORCHESTRATION_OPERATE, SETTINGS_WRITE};
use crate::live::Live;
use crate::theme::Theme;

pub use strings as copy;

/// Gets each request as its method and input.
pub type OnMutation = Arc<dyn Fn(&[(&str, Value)]) + Send + Sync>;

const UPSERT: &str = "server.upsertKeybinding";
const REMOVE: &str = "server.removeKeybinding";

/// One change to send to the server.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub method: &'static str,
    pub input: Value,
}

/// What the server says, at one moment.
#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub state: ServerState,
    pub can_write: bool,
    pub can_open: bool,
    pub config_path: Option<String>,
    /// `availableEditors`.
    pub editors: Vec<String>,
    pub bindings: Vec<Binding>,
}

impl Server {
    pub fn from_config(
        state: ServerState,
        can_write: bool,
        can_open: bool,
        config: &Value,
    ) -> Self {
        Self {
            state,
            can_write,
            can_open,
            config_path: config["keybindingsConfigPath"].as_str().map(str::to_owned),
            editors: config["availableEditors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|id| id.as_str().map(str::to_owned))
                .collect(),
            bindings: bindings_from_json(&config["keybindings"]),
        }
    }

    pub fn read(cx: &App) -> Self {
        let config = ready_config(cx);
        Self::from_config(
            ServerState::read(cx),
            holds_scope(SETTINGS_WRITE, cx),
            holds_scope(ORCHESTRATION_OPERATE, cx),
            config.as_deref().unwrap_or(&Value::Null),
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeybindingsModel {
    server: Server,
    pub rows: Vec<KeybindingRow>,
    pub query: String,
    pub editing: Option<String>,
    pub new_row_open: bool,
    pub command_draft: Option<String>,
    pub key_draft: String,
    pub when_draft: String,
    pub saving: bool,
    pub notice: Option<String>,
}

impl KeybindingsModel {
    pub fn new(server: Server) -> Self {
        let mut model = Self {
            server,
            rows: Vec::new(),
            query: String::new(),
            editing: None,
            new_row_open: false,
            command_draft: None,
            key_draft: String::new(),
            when_draft: String::new(),
            saving: false,
            notice: None,
        };
        model.rebuild();
        model
    }

    /// A connected server with the rules of `fixture.json`, for tests and pictures.
    pub fn recorded() -> Self {
        let config: Value = serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
        Self::new(Server::from_config(ServerState::Ready, true, true, &config))
    }

    pub fn server(&self) -> &Server {
        &self.server
    }

    /// Takes over what the server says now; the open editor stays.
    pub fn follow(&mut self, server: Server) -> bool {
        if self.server == server {
            return false;
        }
        self.server = server;
        self.rebuild();
        true
    }

    fn rebuild(&mut self) {
        self.rows = if self.server.state == ServerState::Ready {
            let merged = merge_with_defaults(self.server.bindings.clone());
            build_keybinding_rows(&merged, cfg!(target_os = "macos"))
        } else {
            Vec::new()
        };
    }

    pub fn can_write(&self) -> bool {
        self.server.can_write && !self.saving
    }

    pub fn set_query(&mut self, query: &str) {
        self.query = query.to_owned();
    }

    pub fn filtered_rows(&self) -> Vec<KeybindingRow> {
        filter_keybinding_rows(&self.rows, &self.query)
    }

    fn row(&self, id: &str) -> Option<&KeybindingRow> {
        self.rows.iter().find(|row| row.id == id)
    }

    pub fn edit(&mut self, id: &str) {
        let Some(row) = self.row(id).cloned() else {
            return;
        };
        self.close_editor();
        self.editing = Some(row.id);
        self.key_draft = row.key;
        self.when_draft = row.when;
    }

    pub fn close_editor(&mut self) {
        self.editing = None;
        self.new_row_open = false;
        self.command_draft = None;
        self.notice = None;
        self.key_draft.clear();
        self.when_draft.clear();
    }

    pub fn start_new(&mut self) {
        self.close_editor();
        self.new_row_open = true;
    }

    pub fn record_shortcut(&mut self, input: &str) {
        self.key_draft = Shortcut::parse(input).to_input();
        self.notice = None;
    }

    pub fn editor_conflicts(&self) -> Vec<String> {
        let row_id = self.editing.as_deref().unwrap_or("new");
        keybinding_conflict_labels(
            &self.rows,
            row_id,
            &self.key_draft,
            &self.when_draft,
            cfg!(target_os = "macos"),
        )
    }

    /// Whether a new keybinding has all it needs.
    pub fn can_save(&self) -> bool {
        self.can_write()
            && !self.key_draft.trim().is_empty()
            && (self.editing.is_some() || self.command_draft.is_some())
    }

    fn send(&mut self, method: &'static str, input: Value) -> Request {
        self.saving = true;
        Request { method, input }
    }

    fn upsert(&mut self, command: &str, key: &str, when: &str, replace: Option<Value>) -> Request {
        let mut input = target(command, key.trim(), when.trim());
        if let Some(replace) = replace {
            input["replace"] = replace;
        }
        self.send(UPSERT, input)
    }

    /// The request that saves the open editor; `None` when it cannot be saved.
    pub fn save_editor(&mut self) -> Option<Request> {
        if !self.can_save() {
            return None;
        }
        let when = match parse_when_expression_draft(&self.when_draft) {
            Ok(when) => when.unwrap_or_default(),
            Err(error) => {
                self.notice = Some(error);
                return None;
            }
        };
        let previous = self.editing.as_deref().and_then(|id| self.row(id));
        let command = previous
            .map(|row| row.command.clone())
            .or_else(|| self.command_draft.clone())?;
        let replace = previous.map(|row| target(&row.command, &row.key, &row.when));
        let key = self.key_draft.clone();
        Some(self.upsert(&command, &key, &when, replace))
    }

    fn writable_row(&self, id: &str) -> Option<KeybindingRow> {
        self.row(id).filter(|_| self.can_write()).cloned()
    }

    pub fn remove_row(&mut self, id: &str) -> Option<Request> {
        let row = self.writable_row(id)?;
        let input = target(&row.command, &row.key, &row.when);
        Some(self.send(REMOVE, input))
    }

    pub fn unassign_row(&mut self, id: &str) -> Option<Request> {
        let row = self.writable_row(id)?;
        if row.source != KeybindingSource::Default {
            return None;
        }
        let replace = target(&row.command, &row.key, &row.when);
        Some(self.upsert(&row.command, &row.key, "false", Some(replace)))
    }

    pub fn reset_row(&mut self, id: &str) -> Option<Request> {
        let row = self.writable_row(id)?;
        let key = row.default_key.as_deref()?;
        let replace = target(&row.command, &row.key, &row.when);
        Some(self.upsert(&row.command, key, &row.default_when, Some(replace)))
    }

    /// Takes the answer to a request: the rules as they are now, or why nothing changed.
    pub fn answered(&mut self, answer: Result<&Value, ()>) {
        self.saving = false;
        if let Ok(answer) = answer {
            self.server.bindings = bindings_from_json(&answer["keybindings"]);
            self.rebuild();
            self.close_editor();
        }
    }
}

/// A rule as `server.upsertKeybinding` and `server.removeKeybinding` name it.
fn target(command: &str, key: &str, when: &str) -> Value {
    let mut target = json!({ "command": command, "key": key });
    if !when.trim().is_empty() {
        target["when"] = json!(when);
    }
    target
}

/// Opens a window showing the screen; returns the window and screen.
pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: KeybindingsModel,
    on_mutation: OnMutation,
) -> Task<Result<(AnyWindowHandle, Entity<KeybindingsScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_mutation = Arc::clone(&on_mutation);
        cx.new(move |_| KeybindingsScreen::new(theme, model, on_mutation))
    })
}

pub const SCREEN_ID: &str = "S16";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    let theme = shell.theme().clone();
    shell.view("main", SCREEN_ID, window, cx, |_, cx| {
        let mut screen = KeybindingsScreen::new(
            theme,
            KeybindingsModel::new(Server::read(cx)),
            Arc::new(|_| {}),
        );
        screen.live =
            Some(cx.observe_global::<Live>(|screen: &mut KeybindingsScreen, cx| screen.follow(cx)));
        screen
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
