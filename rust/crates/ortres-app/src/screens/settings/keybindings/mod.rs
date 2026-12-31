//! Settings → Keybindings: search, record a shortcut, conflicts, conditions and reset.
//! Follows `KeybindingsSettings.tsx` and `KeybindingsSettings.logic.ts`. Colours, sizes and fonts
//! come from `crate::theme::Theme` (F2). Controls are private to this screen until the F3
//! `crate::ui` controls land, matching the F8 General screen.

pub mod strings;

use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Map, Value, json};

use crate::theme::Theme;

pub use strings as copy;

pub type OnMutation = Arc<dyn Fn(&[(&str, Value)]) + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionPhase {
    Connected,
    Disconnected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenState {
    Loading,
    Disconnected,
    Failed,
    NoPermission,
    Empty,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeybindingSource {
    Default,
    Custom,
    Project,
}

impl KeybindingSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Custom => copy::CUSTOM,
            Self::Project => copy::PROJECT,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub mod_key: bool,
    pub meta_key: bool,
    pub ctrl_key: bool,
    pub alt_key: bool,
    pub shift_key: bool,
    pub key: String,
}

impl Shortcut {
    pub fn parse(input: &str) -> Self {
        let mut shortcut = Self {
            mod_key: false,
            meta_key: false,
            ctrl_key: false,
            alt_key: false,
            shift_key: false,
            key: String::new(),
        };
        for part in input
            .split('+')
            .map(str::trim)
            .filter(|part| !part.is_empty())
        {
            match part.to_ascii_lowercase().as_str() {
                "mod" => shortcut.mod_key = true,
                "meta" | "cmd" | "command" => shortcut.meta_key = true,
                "ctrl" | "control" => shortcut.ctrl_key = true,
                "alt" | "option" => shortcut.alt_key = true,
                "shift" => shortcut.shift_key = true,
                _ => shortcut.key = part.to_ascii_lowercase(),
            }
        }
        shortcut
    }

    pub fn to_input(&self) -> String {
        let mut parts = Vec::new();
        for (pressed, name) in [
            (self.mod_key, "mod"),
            (self.meta_key, "meta"),
            (self.ctrl_key, "ctrl"),
            (self.alt_key, "alt"),
            (self.shift_key, "shift"),
        ] {
            if pressed {
                parts.push(name.to_owned());
            }
        }
        if !self.key.is_empty() {
            parts.push(match self.key.as_str() {
                " " => "space".to_owned(),
                "escape" => "esc".to_owned(),
                other => other.to_owned(),
            });
        }
        parts.join("+")
    }

    pub fn label(&self, mac: bool) -> String {
        let mut parts = Vec::new();
        for (pressed, mac_name, other) in [
            (self.mod_key, "⌘", "Ctrl"),
            (self.meta_key, "⌘", "Meta"),
            (self.ctrl_key, "⌃", "Ctrl"),
            (self.alt_key, "⌥", "Alt"),
            (self.shift_key, "⇧", "Shift"),
        ] {
            if pressed {
                parts.push(if mac { mac_name } else { other }.to_owned());
            }
        }
        if !self.key.is_empty() {
            parts.push(self.key.clone());
        }
        parts.join("+")
    }

    pub fn conflict_key(&self, mac: bool) -> String {
        let mut parts = Vec::new();
        if self.mod_key || self.ctrl_key || (mac && self.meta_key) {
            parts.push("mod".to_owned());
        }
        if self.meta_key && !mac {
            parts.push("meta".to_owned());
        }
        if self.alt_key {
            parts.push("alt".to_owned());
        }
        if self.shift_key {
            parts.push("shift".to_owned());
        }
        parts.push(self.key.clone());
        parts.join("+")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub command: String,
    pub key: String,
    pub when: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeybindingRow {
    pub id: String,
    pub command: String,
    pub key: String,
    pub when: String,
    pub source: KeybindingSource,
    pub is_unassigned: bool,
    pub default_key: Option<String>,
    pub default_when: String,
    pub conflicts: Vec<String>,
    pub preview_labels: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeybindingGroup {
    pub id: &'static str,
    pub title: &'static str,
    pub prefixes: &'static [&'static str],
}

pub const KEYBINDING_GROUPS: [KeybindingGroup; 8] = [
    KeybindingGroup {
        id: "navigation",
        title: copy::NAVIGATION,
        prefixes: &[
            "sidebar",
            "rightPanel",
            "commandPalette",
            "filePicker",
            "projectSearch",
            "editor",
            "issues",
        ],
    },
    KeybindingGroup {
        id: "threads",
        title: copy::THREADS,
        prefixes: &["thread", "chat", "pullRequest"],
    },
    KeybindingGroup {
        id: "composer",
        title: copy::COMPOSER,
        prefixes: &["composer", "modelPicker"],
    },
    KeybindingGroup {
        id: "terminal",
        title: copy::TERMINAL,
        prefixes: &["terminal"],
    },
    KeybindingGroup {
        id: "preview",
        title: copy::PREVIEW_DIFF,
        prefixes: &["preview", "diff"],
    },
    KeybindingGroup {
        id: "appearance",
        title: copy::APPEARANCE,
        prefixes: &["theme", "appearance", "themeEditor"],
    },
    KeybindingGroup {
        id: "scripts",
        title: copy::PROJECT_SCRIPTS,
        prefixes: &["script"],
    },
    KeybindingGroup {
        id: "other",
        title: copy::OTHER,
        prefixes: &[],
    },
];

pub fn shortcut_to_keybinding_parts(shortcut: &Shortcut) -> Vec<String> {
    let mut parts = Vec::new();
    if shortcut.mod_key {
        parts.push("mod".to_owned());
    }
    if shortcut.meta_key {
        parts.push("meta".to_owned());
    }
    if shortcut.ctrl_key {
        parts.push("ctrl".to_owned());
    }
    if shortcut.alt_key {
        parts.push("alt".to_owned());
    }
    if shortcut.shift_key {
        parts.push("shift".to_owned());
    }
    parts.push(match shortcut.key.as_str() {
        " " => "space".to_owned(),
        "escape" => "esc".to_owned(),
        key => key.to_owned(),
    });
    parts
}

pub fn shortcut_to_keybinding_input(shortcut: &Shortcut) -> String {
    shortcut_to_keybinding_parts(shortcut).join("+")
}

pub fn parse_when_expression_draft(expression: &str) -> Result<Option<String>, String> {
    let trimmed = expression.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let normalized = trimmed
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect::<String>();
    if !is_when_expression(trimmed) {
        return Err(copy::INVALID_WHEN.to_owned());
    }
    Ok(Some(normalized))
}

/// The grammar of `parseKeybindingWhenExpression`: names joined by `&&` and `||`, with `!` and
/// parentheses.
fn is_when_expression(expression: &str) -> bool {
    let mut rest = expression.trim_start();
    let mut needs_value = true;
    let mut depth = 0_usize;
    while let Some(first) = rest.chars().next() {
        let taken = if needs_value {
            match first {
                '!' => 1,
                '(' => {
                    depth += 1;
                    1
                }
                _ if first.is_ascii_alphabetic() || first == '_' => {
                    needs_value = false;
                    rest.find(|ch: char| {
                        !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'))
                    })
                    .unwrap_or(rest.len())
                }
                _ => return false,
            }
        } else if rest.starts_with("&&") || rest.starts_with("||") {
            needs_value = true;
            2
        } else if first == ')' && depth > 0 {
            depth -= 1;
            1
        } else {
            return false;
        };
        rest = rest[taken..].trim_start();
    }
    !needs_value && depth == 0
}

pub fn conflicts_with_when(left: &str, right: &str) -> bool {
    if left == "false" || right == "false" {
        return false;
    }
    left.is_empty() || right.is_empty() || left == right
}

pub fn keybinding_conflict_labels(
    rows: &[KeybindingRow],
    row_id: &str,
    key: &str,
    when: &str,
    mac: bool,
) -> Vec<String> {
    if key.trim().is_empty() {
        return Vec::new();
    }
    let shortcut = Shortcut::parse(key);
    if shortcut.key.is_empty() {
        return Vec::new();
    }
    let conflict_key = shortcut.conflict_key(mac);
    let mut labels: BTreeSet<String> = BTreeSet::new();
    for candidate in rows {
        if candidate.id != row_id
            && Shortcut::parse(&candidate.key).conflict_key(mac) == conflict_key
            && conflicts_with_when(&candidate.when, when)
        {
            labels.insert(command_label(&candidate.command));
        }
    }
    labels.into_iter().collect()
}

pub fn command_label(command: &str) -> String {
    match command {
        "sidebar.toggle" => copy::SIDEBAR_TOGGLE.to_owned(),
        "terminal.toggle" => copy::TERMINAL_TOGGLE.to_owned(),
        "terminal.close" => copy::TERMINAL_CLOSE.to_owned(),
        other => other.to_owned(),
    }
}

pub fn group_for_command(command: &str) -> &'static KeybindingGroup {
    let prefix = command.split('.').next().unwrap_or("");
    KEYBINDING_GROUPS
        .iter()
        .find(|group| group.prefixes.contains(&prefix))
        .unwrap_or(&KEYBINDING_GROUPS[7])
}

pub fn group_keybinding_rows(rows: &[KeybindingRow]) -> Vec<KeybindingGroup> {
    let mut used: BTreeSet<&'static str> = BTreeSet::new();
    for row in rows {
        used.insert(group_for_command(&row.command).id);
    }
    KEYBINDING_GROUPS
        .iter()
        .filter(|group| used.contains(group.id))
        .cloned()
        .collect()
}

pub fn filter_keybinding_rows(rows: &[KeybindingRow], query: &str) -> Vec<KeybindingRow> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return rows.to_vec();
    }
    rows.iter()
        .filter(|row| {
            command_label(&row.command).to_lowercase().contains(&query)
                || row.command.to_lowercase().contains(&query)
                || row.key.to_lowercase().contains(&query)
                || row.when.to_lowercase().contains(&query)
        })
        .cloned()
        .collect()
}

pub fn row_source(command: &str, is_default: bool) -> KeybindingSource {
    if command.starts_with("script.") {
        KeybindingSource::Project
    } else if is_default {
        KeybindingSource::Default
    } else {
        KeybindingSource::Custom
    }
}

pub fn build_keybinding_rows(
    bindings: &[Binding],
    defaults: &[Binding],
    mac: bool,
) -> Vec<KeybindingRow> {
    let mut rows: Vec<KeybindingRow> = bindings
        .iter()
        .map(|binding| {
            let parsed = Shortcut::parse(&binding.key);
            let default = defaults
                .iter()
                .find(|entry| entry.command == binding.command);
            let is_default = defaults.iter().any(|entry| {
                entry.command == binding.command
                    && shortcut_to_keybinding_input(&Shortcut::parse(&entry.key))
                        == shortcut_to_keybinding_input(&parsed)
                    && entry.when == binding.when
            });
            KeybindingRow {
                id: format!(
                    "{}\u{0}{}\u{0}{}",
                    binding.command, binding.key, binding.when
                ),
                command: binding.command.clone(),
                key: shortcut_to_keybinding_input(&parsed),
                when: binding.when.clone(),
                source: row_source(&binding.command, is_default),
                is_unassigned: binding.when == "false"
                    && default.is_some_and(|entry| {
                        shortcut_to_keybinding_input(&Shortcut::parse(&entry.key))
                            == shortcut_to_keybinding_input(&parsed)
                    }),
                default_key: default
                    .map(|entry| shortcut_to_keybinding_input(&Shortcut::parse(&entry.key))),
                default_when: default.map(|entry| entry.when.clone()).unwrap_or_default(),
                conflicts: Vec::new(),
                preview_labels: if binding.when == "false" {
                    Vec::new()
                } else {
                    vec![parsed.label(mac)]
                },
            }
        })
        .collect();
    let snapshot = rows.clone();
    for row in &mut rows {
        row.conflicts = keybinding_conflict_labels(&snapshot, &row.id, &row.key, &row.when, mac);
    }
    rows
}

fn default_bindings() -> Vec<Binding> {
    vec![
        Binding {
            command: "sidebar.toggle".into(),
            key: "mod+b".into(),
            when: String::new(),
        },
        Binding {
            command: "terminal.toggle".into(),
            key: "ctrl+`".into(),
            when: "terminalFocus".into(),
        },
        Binding {
            command: "terminal.close".into(),
            key: "ctrl+shift+w".into(),
            when: "terminalFocus".into(),
        },
    ]
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeybindingsModel {
    pub environment_label: String,
    pub connection: ConnectionPhase,
    pub can_write: bool,
    pub loading: bool,
    pub failed: bool,
    pub query: String,
    pub bindings: Vec<Binding>,
    pub rows: Vec<KeybindingRow>,
    pub selected: Option<String>,
    pub editing: Option<String>,
    pub new_row_open: bool,
    pub key_draft: String,
    pub when_draft: String,
    pub recording: bool,
    pub saving: bool,
    pub notice: Option<String>,
    pub config_path: Option<String>,
}

impl KeybindingsModel {
    pub fn from_fixture(value: &Value) -> Self {
        let environment = value
            .get("environment")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let bindings: Vec<Binding> = value
            .get("keybindings")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| Binding {
                        command: item
                            .get("command")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        key: item
                            .get("key")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        when: item
                            .get("when")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let rows = build_keybinding_rows(&bindings, &default_bindings(), cfg!(target_os = "macos"));
        Self {
            environment_label: environment
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("This machine")
                .to_owned(),
            connection: if environment
                .get("connected")
                .and_then(Value::as_bool)
                .unwrap_or(true)
            {
                ConnectionPhase::Connected
            } else {
                ConnectionPhase::Disconnected
            },
            can_write: environment
                .get("canWrite")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            loading: value
                .get("loading")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            failed: value
                .get("failed")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            query: String::new(),
            bindings,
            rows,
            selected: None,
            editing: None,
            new_row_open: false,
            key_draft: String::new(),
            when_draft: String::new(),
            recording: false,
            saving: false,
            notice: None,
            config_path: None,
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(&serde_json::from_str(include_str!("fixture.json")).unwrap_or(json!({})))
    }

    pub fn page_state(&self) -> ScreenState {
        if self.loading {
            ScreenState::Loading
        } else if self.connection == ConnectionPhase::Disconnected {
            ScreenState::Disconnected
        } else if self.failed {
            ScreenState::Failed
        } else if !self.can_write {
            ScreenState::NoPermission
        } else if self.rows.is_empty() {
            ScreenState::Empty
        } else {
            ScreenState::Ready
        }
    }

    pub fn set_query(&mut self, query: &str) {
        self.query = query.to_owned();
        self.selected = None;
    }

    pub fn filtered_rows(&self) -> Vec<KeybindingRow> {
        filter_keybinding_rows(&self.rows, &self.query)
    }

    pub fn visible_rows(&self, scroll_top: f32, viewport_height: f32) -> Range<usize> {
        visible_range(
            scroll_top,
            viewport_height,
            48.0,
            self.filtered_rows().len(),
        )
    }

    pub fn edit(&mut self, id: &str) {
        let Some(row) = self.rows.iter().find(|row| row.id == id) else {
            return;
        };
        self.editing = Some(id.to_owned());
        self.new_row_open = false;
        self.key_draft = row.key.clone();
        self.when_draft = row.when.clone();
        self.recording = false;
        self.notice = None;
    }

    pub fn close_editor(&mut self) {
        self.editing = None;
        self.new_row_open = false;
        self.key_draft.clear();
        self.when_draft.clear();
        self.recording = false;
    }

    pub fn start_new(&mut self) {
        self.editing = None;
        self.new_row_open = true;
        self.key_draft.clear();
        self.when_draft.clear();
        self.recording = true;
    }

    pub fn record_shortcut(&mut self, input: &str) {
        let parsed = Shortcut::parse(input);
        self.key_draft = shortcut_to_keybinding_input(&parsed);
        self.recording = false;
    }

    pub fn editor_conflicts(&self) -> Vec<String> {
        let row_id = self.editing.as_deref().unwrap_or("");
        keybinding_conflict_labels(
            &self.rows,
            row_id,
            &self.key_draft,
            &self.when_draft,
            cfg!(target_os = "macos"),
        )
    }

    pub fn validate_editor(&self) -> Result<(), String> {
        if self.key_draft.trim().is_empty() {
            return Err(copy::UNASSIGNED.to_owned());
        }
        parse_when_expression_draft(&self.when_draft)?;
        Ok(())
    }

    /// The one mutation path for saving a row.
    pub fn save_editor(&mut self, on_mutation: &OnMutation) -> Result<(), String> {
        self.validate_editor()?;
        if !self.can_write {
            return Ok(());
        }
        let when = self.when_draft.trim().to_owned();
        let new_binding = if let Some(id) = &self.editing {
            let Some(row) = self.rows.iter().find(|row| &row.id == id).cloned() else {
                return Err(copy::SAVE_ERROR.to_owned());
            };
            Binding {
                command: row.command,
                key: self.key_draft.clone(),
                when,
            }
        } else {
            let command = self
                .rows
                .iter()
                .find(|row| row.when == when)
                .map(|row| row.command.clone())
                .unwrap_or_else(|| "terminal.toggle".to_owned());
            Binding {
                command,
                key: self.key_draft.clone(),
                when,
            }
        };
        let previous = self
            .editing
            .as_deref()
            .and_then(|id| self.rows.iter().find(|row| row.id == id))
            .cloned();
        let mut patch = Map::new();
        let id = format!(
            "{}\u{0}{}\u{0}{}",
            new_binding.command, new_binding.key, new_binding.when
        );
        patch.insert(
            new_binding.command.clone(),
            json!({
                "key": new_binding.key,
                "when": new_binding.when.clone(),
                "source": "Custom",
            }),
        );
        if let Some(previous) = &previous {
            if previous.id != id && previous.command != new_binding.command {
                patch.insert(previous.command.clone(), Value::Null);
            }
        }
        if let Some(previous) = &previous {
            if let Some(row) = self.rows.iter_mut().find(|row| row.id == previous.id) {
                row.id = id;
                row.key = new_binding.key.clone();
                row.when = new_binding.when.clone();
                row.source = KeybindingSource::Custom;
            }
        } else {
            self.rows.push(KeybindingRow {
                id,
                command: new_binding.command.clone(),
                key: new_binding.key.clone(),
                when: new_binding.when.clone(),
                source: KeybindingSource::Custom,
                is_unassigned: false,
                default_key: None,
                default_when: String::new(),
                conflicts: Vec::new(),
                preview_labels: Vec::new(),
            });
        }
        self.close_editor();
        on_mutation(&[("keybindings", Value::Object(patch))]);
        Ok(())
    }

    pub fn remove_row(&mut self, id: &str, on_mutation: &OnMutation) {
        if !self.can_write {
            return;
        }
        let Some(row) = self.rows.iter().find(|row| row.id == id).cloned() else {
            return;
        };
        self.rows.retain(|row| row.id != id);
        on_mutation(&[("keybindings", json!({ row.command: null }))]);
    }

    pub fn unassign_row(&mut self, id: &str, on_mutation: &OnMutation) {
        if !self.can_write {
            return;
        }
        let Some(row) = self.rows.iter_mut().find(|row| row.id == id) else {
            return;
        };
        row.when = "false".to_owned();
        row.is_unassigned = true;
        let command = row.command.clone();
        let key = row.key.clone();
        row.id = format!("{command}\u{0}{key}\u{0}false");
        on_mutation(&[(
            "keybindings",
            json!({ command: { "key": key, "when": "false" } }),
        )]);
    }

    pub fn reset_row(&mut self, id: &str, on_mutation: &OnMutation) {
        if !self.can_write {
            return;
        }
        let Some(row) = self.rows.iter_mut().find(|row| row.id == id) else {
            return;
        };
        if row.source != KeybindingSource::Custom {
            return;
        }
        let Some(default_key) = row.default_key.clone() else {
            return;
        };
        row.key = default_key.clone();
        row.when = row.default_when.clone();
        row.source = KeybindingSource::Default;
        let command = row.command.clone();
        let when = row.when.clone();
        row.id = format!("{command}\u{0}{default_key}\u{0}{when}");
        on_mutation(&[("keybindings", json!({ command: null }))]);
    }

    pub fn move_selection(&mut self, delta: i32) {
        let rows = self.filtered_rows();
        if rows.is_empty() {
            self.selected = None;
            return;
        }
        let current = rows
            .iter()
            .position(|row| Some(&row.id) == self.selected.as_ref())
            .map(|index| index as i32)
            .unwrap_or(0);
        let next = (current + delta).clamp(0, rows.len() as i32 - 1) as usize;
        self.selected = Some(rows[next].id.clone());
    }

    pub fn escape(&mut self) {
        if self.editing.is_some() || self.new_row_open {
            self.close_editor();
        } else if !self.query.is_empty() {
            self.set_query("");
        }
    }
}

pub fn visible_range(
    scroll_top: f32,
    viewport_height: f32,
    row_height: f32,
    total: usize,
) -> Range<usize> {
    if total == 0 || viewport_height <= 0.0 || row_height <= 0.0 {
        return 0..0;
    }
    let first = ((scroll_top / row_height).floor().max(0.0) as usize).min(total);
    let visible = (viewport_height / row_height).ceil().max(1.0) as usize;
    first..(first + visible).min(total)
}

pub struct KeybindingsScreen {
    theme: Theme,
    model: KeybindingsModel,
    on_mutation: OnMutation,
}

impl KeybindingsScreen {
    pub fn new(theme: Theme, model: KeybindingsModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
        }
    }

    pub fn model(&self) -> &KeybindingsModel {
        &self.model
    }

    fn button(
        &self,
        id: String,
        label: &'static str,
        primary: bool,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = &self.theme;
        div()
            .id(SharedString::from(id))
            .px_3()
            .py_1()
            .rounded(theme.sizes.radius_sm)
            .border_1()
            .border_color(if primary {
                theme.colors.primary
            } else {
                theme.colors.border
            })
            .bg(if primary {
                theme.colors.primary
            } else {
                theme.colors.secondary
            })
            .text_color(if primary {
                theme.colors.primary_foreground
            } else {
                theme.colors.secondary_foreground
            })
            .text_size(theme.typography.text_2xs)
            .cursor_pointer()
            .child(label)
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                    action(this, cx);
                }),
            )
            .into_any_element()
    }
}

impl Render for KeybindingsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let state = self.model.page_state();
        let read_only = !self.model.can_write;
        let mut content: Vec<AnyElement> = Vec::new();
        match state {
            ScreenState::Loading => {
                content.push(
                    div()
                        .text_color(theme.colors.muted_foreground)
                        .child(copy::SEARCH_KEYBINDINGS)
                        .into_any_element(),
                );
            }
            ScreenState::Disconnected => {
                content.push(div().child(copy::CONNECT_ENV).into_any_element());
            }
            ScreenState::Failed => {
                content.push(
                    div()
                        .child(copy::SAVE_ERROR_TITLE)
                        .text_color(theme.colors.error)
                        .into_any_element(),
                );
            }
            ScreenState::NoPermission => {
                content.push(
                    div()
                        .text_color(theme.colors.muted_foreground)
                        .child(copy::READ_ONLY)
                        .into_any_element(),
                );
            }
            ScreenState::Empty => {
                content.push(div().child(copy::NO_MATCHING).into_any_element());
            }
            ScreenState::Ready => {
                let current_query = self.model.query.clone();
                content.push(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .px_3()
                                .py_1()
                                .rounded(theme.sizes.radius_sm)
                                .border_1()
                                .border_color(theme.colors.border)
                                .bg(theme.colors.input)
                                .text_color(if current_query.is_empty() {
                                    theme.colors.placeholder
                                } else {
                                    theme.colors.foreground
                                })
                                .child(if current_query.is_empty() {
                                    copy::SEARCH_KEYBINDINGS.to_owned()
                                } else {
                                    current_query.clone()
                                }),
                        )
                        .children((!read_only).then(|| {
                            self.button(
                                "add-keybinding".to_owned(),
                                copy::ADD_KEYBINDING,
                                true,
                                |this, cx| {
                                    this.model.start_new();
                                    cx.notify();
                                },
                                cx,
                            )
                        }))
                        .into_any_element(),
                );
                if let Some(notice) = &self.model.notice {
                    content.push(
                        div()
                            .text_color(theme.colors.error)
                            .text_size(theme.typography.text_2xs)
                            .child(notice.clone())
                            .into_any_element(),
                    );
                }
                let rows = self.model.filtered_rows();
                let visible = visible_range(0.0, 900.0, 48.0, rows.len());
                let mut row_elements = Vec::new();
                for row in &rows[visible] {
                    let id = row.id.clone();
                    let mut actions = Vec::new();
                    if !read_only {
                        actions.push(self.button(
                            format!("edit-{id}"),
                            copy::SAVE,
                            false,
                            {
                                let id = id.clone();
                                move |this, cx| {
                                    this.model.edit(&id);
                                    cx.notify();
                                }
                            },
                            cx,
                        ));
                        if row.source == KeybindingSource::Custom && row.default_key.is_some() {
                            let on_mutation = Arc::clone(&self.on_mutation);
                            actions.push(self.button(
                                format!("reset-{id}"),
                                copy::RESET_TO_DEFAULT,
                                false,
                                {
                                    let id = id.clone();
                                    move |this, cx| {
                                        this.model.reset_row(&id, &on_mutation);
                                        cx.notify();
                                    }
                                },
                                cx,
                            ));
                        }
                        let on_mutation = Arc::clone(&self.on_mutation);
                        actions.push(self.button(
                            format!("remove-{id}"),
                            copy::REMOVE,
                            false,
                            move |this, cx| {
                                this.model.remove_row(&id, &on_mutation);
                                cx.notify();
                            },
                            cx,
                        ));
                    }
                    let conflicts = if row.conflicts.is_empty() {
                        String::new()
                    } else {
                        format!("{} ({})", copy::MATCHING_WINS, row.conflicts.join(", "))
                    };
                    let key_label = if row.key.is_empty() {
                        copy::UNASSIGNED.to_owned()
                    } else {
                        row.key.clone()
                    };
                    let when_label = if row.when.is_empty() {
                        copy::ALWAYS.to_owned()
                    } else {
                        row.when.clone()
                    };
                    row_elements.push(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .py_3()
                            .border_b_1()
                            .border_color(theme.colors.border)
                            .child(
                                div()
                                    .flex()
                                    .justify_between()
                                    .items_center()
                                    .gap_4()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(command_label(&row.command))
                                            .child(
                                                div()
                                                    .flex()
                                                    .gap_2()
                                                    .text_size(theme.typography.text_2xs)
                                                    .text_color(theme.colors.muted_foreground)
                                                    .child(key_label)
                                                    .child(when_label)
                                                    .child(row.source.label()),
                                            ),
                                    )
                                    .child(div().flex().gap_1().children(actions)),
                            )
                            .children((!conflicts.is_empty()).then(|| {
                                div()
                                    .text_size(theme.typography.text_2xs)
                                    .text_color(theme.colors.warning)
                                    .child(conflicts)
                            }))
                            .into_any_element(),
                    );
                }
                content.push(
                    div()
                        .flex()
                        .flex_col()
                        .rounded(theme.sizes.radius_xl)
                        .border_1()
                        .border_color(theme.colors.border)
                        .bg(theme.colors.card)
                        .px_4()
                        .children(row_elements)
                        .into_any_element(),
                );
            }
        }

        if self.model.editing.is_some() || self.model.new_row_open {
            let conflicts = self.model.editor_conflicts();
            let draft = self.model.key_draft.clone();
            let when = self.model.when_draft.clone();
            content.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_4()
                    .rounded(theme.sizes.radius_xl)
                    .border_1()
                    .border_color(theme.colors.border)
                    .bg(theme.colors.popover)
                    .child(if self.model.new_row_open {
                        copy::NEW_KEYBINDING
                    } else {
                        copy::EDIT_SHORTCUT
                    })
                    .child(
                        div()
                            .text_size(theme.typography.text_2xs)
                            .text_color(theme.colors.muted_foreground)
                            .child(if draft.is_empty() {
                                copy::PRESS_SHORTCUT.to_owned()
                            } else {
                                draft.clone()
                            }),
                    )
                    .child(
                        div()
                            .text_size(theme.typography.text_2xs)
                            .text_color(theme.colors.muted_foreground)
                            .child(if when.is_empty() {
                                copy::ALWAYS.to_owned()
                            } else {
                                when.clone()
                            }),
                    )
                    .children((!conflicts.is_empty()).then(|| {
                        div()
                            .text_color(theme.colors.warning)
                            .text_size(theme.typography.text_2xs)
                            .child(conflicts.join(", "))
                    }))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(self.button(
                                "editor-cancel".to_owned(),
                                copy::CANCEL,
                                false,
                                |this, cx| {
                                    this.model.close_editor();
                                    cx.notify();
                                },
                                cx,
                            ))
                            .child(self.button(
                                "editor-save".to_owned(),
                                copy::SAVE,
                                true,
                                |this, cx| {
                                    let on_mutation = Arc::clone(&this.on_mutation);
                                    if let Err(error) = this.model.save_editor(&on_mutation) {
                                        this.model.notice = Some(error);
                                    }
                                    cx.notify();
                                },
                                cx,
                            )),
                    )
                    .into_any_element(),
            );
        }

        div()
            .id("settings-keybindings")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(theme.typography.interface_size)
            .child(
                div()
                    .max_w(px(900.0))
                    .mx_auto()
                    .p_6()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(div().text_size(px(20.0)).child(copy::KEYBINDINGS))
                    .children(content),
            )
    }
}

/// Opens a window showing the screen with the recorded fixture; returns the window and screen.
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

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S16";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
