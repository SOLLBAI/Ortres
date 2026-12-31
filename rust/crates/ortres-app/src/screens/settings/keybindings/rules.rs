//! The rules of `KeybindingsSettings.logic.ts` and `packages/shared/src/keybindings.ts`.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use serde_json::Value;

use super::{copy, defaults};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeybindingSource {
    Default,
    Custom,
    Project,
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeybindingGroup {
    pub id: &'static str,
    pub title: &'static str,
    pub prefixes: &'static [&'static str],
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

/// A condition as the server holds it (`KeybindingWhenNode`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum When {
    Identifier(String),
    Not(Box<When>),
    And(Box<When>, Box<When>),
    Or(Box<When>, Box<When>),
}

const MAX_WHEN_DEPTH: usize = 64;

impl When {
    pub fn parse(expression: &str) -> Option<Self> {
        let mut parser = Parser {
            rest: expression.trim(),
        };
        let node = parser.or(0)?;
        parser.rest.is_empty().then_some(node)
    }

    pub fn from_json(node: &Value) -> Option<Self> {
        let child = |key: &str| Self::from_json(&node[key]).map(Box::new);
        Some(match node["type"].as_str()? {
            "identifier" => Self::Identifier(node["name"].as_str()?.to_owned()),
            "not" => Self::Not(child("node")?),
            "and" => Self::And(child("left")?, child("right")?),
            "or" => Self::Or(child("left")?, child("right")?),
            _ => return None,
        })
    }

    /// `whenAstToExpression`: groups stand in parentheses.
    pub fn expression(&self) -> String {
        let wrap = |node: &When| match node {
            Self::Identifier(_) | Self::Not(_) => node.expression(),
            _ => format!("({})", node.expression()),
        };
        match self {
            Self::Identifier(name) => name.clone(),
            Self::Not(node) => format!("!{}", wrap(node)),
            Self::And(left, right) => format!("{} && {}", wrap(left), wrap(right)),
            Self::Or(left, right) => format!("{} || {}", wrap(left), wrap(right)),
        }
    }

    fn identifiers<'a>(&'a self, into: &mut BTreeSet<&'a str>) {
        match self {
            Self::Identifier(name) => {
                into.insert(name);
            }
            Self::Not(node) => node.identifiers(into),
            Self::And(left, right) | Self::Or(left, right) => {
                left.identifiers(into);
                right.identifiers(into);
            }
        }
    }
}

struct Parser<'a> {
    rest: &'a str,
}

impl Parser<'_> {
    fn take(&mut self, token: &str) -> bool {
        match self.rest.strip_prefix(token) {
            Some(rest) => {
                self.rest = rest.trim_start();
                true
            }
            None => false,
        }
    }

    fn or(&mut self, depth: usize) -> Option<When> {
        let mut left = self.and(depth)?;
        while self.take("||") {
            left = When::Or(Box::new(left), Box::new(self.and(depth)?));
        }
        Some(left)
    }

    fn and(&mut self, depth: usize) -> Option<When> {
        let mut left = self.unary(depth)?;
        while self.take("&&") {
            left = When::And(Box::new(left), Box::new(self.unary(depth)?));
        }
        Some(left)
    }

    fn unary(&mut self, depth: usize) -> Option<When> {
        let mut nots = 0;
        while self.take("!") {
            nots += 1;
            if nots > MAX_WHEN_DEPTH {
                return None;
            }
        }
        let mut node = self.primary(depth)?;
        for _ in 0..nots {
            node = When::Not(Box::new(node));
        }
        Some(node)
    }

    fn primary(&mut self, depth: usize) -> Option<When> {
        if depth > MAX_WHEN_DEPTH {
            return None;
        }
        if self.take("(") {
            let node = self.or(depth + 1)?;
            return self.take(")").then_some(node);
        }
        let first = self.rest.chars().next()?;
        if !(first.is_ascii_alphabetic() || first == '_') {
            return None;
        }
        let end = self
            .rest
            .find(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-')))
            .unwrap_or(self.rest.len());
        let (name, rest) = self.rest.split_at(end);
        let node = When::Identifier(name.to_owned());
        self.rest = rest.trim_start();
        Some(node)
    }
}

/// The condition as it is saved; `None` for no condition.
pub fn parse_when_expression_draft(expression: &str) -> Result<Option<String>, String> {
    if expression.trim().is_empty() {
        return Ok(None);
    }
    When::parse(expression)
        .map(|node| Some(node.expression()))
        .ok_or_else(|| copy::INVALID_WHEN.to_owned())
}

const CORE_WHEN_VARIABLES: [&str; 7] = [
    "terminalFocus",
    "terminalOpen",
    "previewOpen",
    "isWeb",
    "isDesktop",
    "true",
    "false",
];

/// The names in a condition that no default binding and no runtime provides.
pub fn unknown_when_variables(expression: &str) -> Vec<String> {
    let Some(node) = When::parse(expression) else {
        return Vec::new();
    };
    let known: Vec<When> = defaults::DEFAULTS
        .iter()
        .filter_map(|(_, _, when)| When::parse(when))
        .collect();
    let mut names = BTreeSet::new();
    for node in &known {
        node.identifiers(&mut names);
    }
    names.extend(CORE_WHEN_VARIABLES);
    let mut used = BTreeSet::new();
    node.identifiers(&mut used);
    used.into_iter()
        .filter(|name| !names.contains(name))
        .map(str::to_owned)
        .collect()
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
    if let Some((_, label)) = copy::COMMAND_LABELS.iter().find(|(id, _)| *id == command) {
        return (*label).to_owned();
    }
    if let Some(name) = command
        .strip_prefix("script.")
        .and_then(|rest| rest.strip_suffix(".run"))
    {
        return copy::RUN_SCRIPT.replace("{name}", &title_case(name));
    }
    command
        .split('.')
        .map(title_case)
        .collect::<Vec<_>>()
        .join(": ")
}

fn title_case(segment: &str) -> String {
    let mut words = String::new();
    let mut previous: Option<char> = None;
    for ch in segment.chars() {
        if matches!(ch, '-' | '_' | ' ') {
            previous = Some(' ');
            continue;
        }
        let starts = previous.is_none_or(|before| {
            before == ' '
                || ((before.is_ascii_lowercase() || before.is_ascii_digit())
                    && ch.is_ascii_uppercase())
        });
        if starts {
            if !words.is_empty() {
                words.push(' ');
            }
            words.extend(ch.to_uppercase());
        } else {
            words.push(ch);
        }
        previous = Some(ch);
    }
    words
}

/// What a key press records, spelled as `keybindings.json` spells it. A bare Escape records
/// nothing: it leaves the editor.
pub fn recorded_input(
    control: bool,
    alt: bool,
    shift: bool,
    platform: bool,
    key: &str,
    mac: bool,
) -> Option<String> {
    if key == "escape" && !(control || alt || shift || platform) {
        return None;
    }
    let shortcut = Shortcut {
        mod_key: if mac { platform } else { control },
        meta_key: !mac && platform,
        ctrl_key: mac && control,
        alt_key: alt,
        shift_key: shift,
        key: key.to_ascii_lowercase(),
    };
    Some(shortcut_to_keybinding_input(&shortcut))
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

/// What a key press records, spelled as `keybindings.json` spells it. A bare Escape records
/// nothing: it leaves the editor.
pub fn recorded_input(
    control: bool,
    alt: bool,
    shift: bool,
    platform: bool,
    key: &str,
    mac: bool,
) -> Option<String> {
    if key == "escape" && !(control || alt || shift || platform) {
        return None;
    }
    let shortcut = Shortcut {
        mod_key: if mac { platform } else { control },
        meta_key: !mac && platform,
        ctrl_key: mac && control,
        alt_key: alt,
        shift_key: shift,
        key: key.to_ascii_lowercase(),
    };
    Some(shortcut_to_keybinding_input(&shortcut))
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
                || source_word(row.source).contains(&query)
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

fn source_word(source: KeybindingSource) -> &'static str {
    match source {
        KeybindingSource::Default => "default",
        KeybindingSource::Custom => "custom",
        KeybindingSource::Project => "project",
    }
}

/// A stored shortcut as `keybindings.json` spells it.
fn spelled(key: &str) -> String {
    Shortcut::parse(key).to_input()
}

fn default_bindings() -> Vec<Binding> {
    defaults::DEFAULTS
        .iter()
        .map(|(key, command, when)| Binding {
            command: (*command).to_owned(),
            key: spelled(key),
            when: When::parse(when).map_or_else(String::new, |node| node.expression()),
        })
        .collect()
}

/// The bindings the server resolved (`ResolvedKeybindingsConfig`), as they are spelled.
pub fn bindings_from_json(rules: &Value) -> Vec<Binding> {
    let rules = rules.as_array().map_or(&[][..], Vec::as_slice);
    rules
        .iter()
        .filter_map(|rule| {
            let shortcut = &rule["shortcut"];
            let held = |name: &str| shortcut[name].as_bool().unwrap_or(false);
            let key = Shortcut {
                mod_key: held("modKey"),
                meta_key: held("metaKey"),
                ctrl_key: held("ctrlKey"),
                alt_key: held("altKey"),
                shift_key: held("shiftKey"),
                key: shortcut["key"].as_str()?.to_owned(),
            };
            Some(Binding {
                command: rule["command"].as_str()?.to_owned(),
                key: key.to_input(),
                when: When::from_json(&rule["whenAst"])
                    .map_or_else(String::new, |node| node.expression()),
            })
        })
        .collect()
}

const MAX_KEYBINDINGS: usize = 256;

/// `mergeWithDefaultKeybindings`: a command the file names loses its defaults.
pub fn merge_with_defaults(custom: Vec<Binding>) -> Vec<Binding> {
    let mut merged: Vec<Binding> = default_bindings()
        .into_iter()
        .filter(|default| !custom.iter().any(|own| own.command == default.command))
        .collect();
    merged.extend(custom);
    merged.split_off(merged.len().saturating_sub(MAX_KEYBINDINGS))
}

/// `defaultBindingForBinding`.
fn default_for<'a>(
    binding: &Binding,
    all: &[Binding],
    defaults: &'a [Binding],
) -> Option<&'a Binding> {
    let is_bound = |entry: &Binding| {
        all.iter().any(|other| {
            other.command == entry.command
                && other.key == entry.key
                && (other.when == entry.when || other.when == "false")
        })
    };
    let same_command = |entry: &&Binding| entry.command == binding.command;
    let find = |matches: &dyn Fn(&Binding) -> bool| {
        let mut all = defaults.iter().filter(same_command);
        all.find(|entry| matches(entry) && !is_bound(entry))
            .or_else(|| defaults.iter().filter(same_command).find(|it| matches(it)))
    };
    defaults
        .iter()
        .filter(same_command)
        .find(|entry| entry.key == binding.key && entry.when == binding.when)
        .or_else(|| {
            defaults
                .iter()
                .filter(same_command)
                .find(|entry| binding.when == "false" && entry.key == binding.key)
        })
        .or_else(|| find(&|entry| entry.when == binding.when))
        .or_else(|| find(&|_| true))
}

/// Usage commands stand together in the order of the usage page.
const USAGE_COMMANDS: [&str; 8] = [
    "usage.open",
    "usage.cost",
    "usage.tokens",
    "usage.limits",
    "usage.period.day",
    "usage.period.week",
    "usage.period.month",
    "usage.period.quarter",
];

fn compare_commands(left: &str, right: &str, words: impl Fn(&str) -> String) -> Ordering {
    let rank = |command: &str| USAGE_COMMANDS.iter().position(|it| *it == command);
    if let (Some(left), Some(right)) = (rank(left), rank(right)) {
        return left.cmp(&right);
    }
    let key = |command: &str| {
        let shown = match rank(command) {
            Some(_) => "usage.cost",
            None => command,
        };
        words(shown).to_lowercase()
    };
    key(left).cmp(&key(right))
}

pub fn build_keybinding_rows(bindings: &[Binding], mac: bool) -> Vec<KeybindingRow> {
    let defaults = default_bindings();
    let mut rows: Vec<KeybindingRow> = Vec::new();
    for binding in bindings {
        let default = default_for(binding, bindings, &defaults);
        let is_default = defaults.contains(binding);
        let row = KeybindingRow {
            id: format!(
                "{}\u{0}{}\u{0}{}",
                binding.command, binding.key, binding.when
            ),
            command: binding.command.clone(),
            key: binding.key.clone(),
            when: binding.when.clone(),
            source: row_source(&binding.command, is_default),
            is_unassigned: binding.when == "false"
                && default.is_some_and(|entry| entry.key == binding.key),
            default_key: default.map(|entry| entry.key.clone()),
            default_when: default.map(|entry| entry.when.clone()).unwrap_or_default(),
            conflicts: Vec::new(),
        };
        match rows.iter_mut().find(|it| it.id == row.id) {
            Some(held) => *held = row,
            None => rows.push(row),
        }
    }
    let snapshot = rows.clone();
    for row in &mut rows {
        row.conflicts = keybinding_conflict_labels(&snapshot, &row.id, &row.key, &row.when, mac);
    }
    rows.sort_by(|left, right| {
        compare_commands(&left.command, &right.command, str::to_owned)
            .then_with(|| left.key.cmp(&right.key))
    });
    rows
}

/// Every command a new keybinding can be for.
pub fn command_options(rows: &[KeybindingRow]) -> Vec<String> {
    let commands: BTreeSet<&str> = defaults::COMMANDS
        .iter()
        .copied()
        .chain(rows.iter().map(|row| row.command.as_str()))
        .collect();
    let mut commands: Vec<String> = commands.into_iter().map(str::to_owned).collect();
    commands.sort_by(|left, right| compare_commands(left, right, command_label));
    commands
}
