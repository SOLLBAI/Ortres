#![allow(dead_code)]

use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::keybinding_shortcut::{Shortcut, parse_shortcut};
use crate::keybinding_when::{WhenNode, parse_when};

pub const MAX_KEYBINDINGS_COUNT: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeybindingRule {
    pub key: String,
    pub command: String,
    pub when: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRule {
    pub command: String,
    pub shortcut: Shortcut,
    pub when_ast: Option<WhenNode>,
}

impl ResolvedRule {
    /// `{"command":…,"shortcut":{…},"whenAst":{…}}`; `whenAst` only when present.
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("command".to_owned(), Value::String(self.command.clone()));
        map.insert("shortcut".to_owned(), self.shortcut.to_json());
        if let Some(when_ast) = &self.when_ast {
            map.insert("whenAst".to_owned(), when_ast.to_json());
        }
        Value::Object(map)
    }
}

const DEFAULT_KEYBINDINGS: &[(&str, &str, Option<&str>)] = &[
    ("mod+b", "sidebar.toggle", None),
    ("f6", "workspace.focusNext", None),
    ("shift+f6", "workspace.focusPrevious", None),
    ("mod+f6", "workspace.focusNext", None),
    ("mod+shift+f6", "workspace.focusPrevious", None),
    ("mod+[", "navigation.back", Some("!terminalFocus")),
    ("mod+]", "navigation.forward", Some("!terminalFocus")),
    ("mod+j", "terminal.toggle", None),
    ("mod+alt+b", "rightPanel.toggle", None),
    ("mod+alt+e", "rightPanel.toggleMaximized", None),
    ("mod+shift+b", "threadPanel.toggle", Some("!terminalFocus")),
    (
        "mod+t",
        "rightPanel.new",
        Some("rightPanelOpen && !terminalFocus"),
    ),
    ("mod+d", "terminal.split", Some("terminalFocus")),
    (
        "mod+shift+d",
        "terminal.splitVertical",
        Some("terminalFocus"),
    ),
    ("mod+shift+d", "composer.dictation", Some("!terminalFocus")),
    ("mod+n", "terminal.new", Some("terminalFocus")),
    ("mod+w", "terminal.close", Some("terminalFocus")),
    ("mod+w", "rightPanel.close", Some("!terminalFocus")),
    ("mod+shift+t", "view.reopenClosed", None),
    ("mod+d", "diff.toggle", Some("!terminalFocus")),
    ("mod+shift+i", "issues.open", Some("!terminalFocus")),
    ("mod+shift+j", "preview.toggle", None),
    ("mod+r", "preview.refresh", Some("previewFocus")),
    ("mod+l", "preview.focusUrl", Some("previewFocus")),
    ("mod+=", "preview.zoomIn", Some("previewFocus")),
    ("mod++", "preview.zoomIn", Some("previewFocus")),
    ("mod+-", "preview.zoomOut", Some("previewFocus")),
    ("mod+0", "preview.resetZoom", Some("previewFocus")),
    ("mod+f", "preview.find", Some("previewFocus")),
    ("mod+k", "commandPalette.toggle", Some("!terminalFocus")),
    ("mod+p", "filePicker.toggle", Some("!terminalFocus")),
    (
        "mod+shift+f",
        "projectSearch.toggle",
        Some("!terminalFocus"),
    ),
    ("mod+u", "usage.open", Some("!terminalFocus")),
    ("mod+alt+a", "theme.select", Some("!terminalFocus")),
    (
        "mod+alt+shift+a",
        "appearance.cycle",
        Some("!terminalFocus"),
    ),
    ("mod+alt+shift+t", "themeEditor.toggle", None),
    ("mod+s", "composer.stash", Some("!terminalFocus")),
    (
        "mod+shift+enter",
        "thread.steerQueuedMessage",
        Some("!terminalFocus"),
    ),
    (
        "alt+arrowup",
        "thread.editQueuedMessage",
        Some("composerFocus"),
    ),
    (
        "mod+enter",
        "composer.sendAlternate",
        Some("composerFocus && turnRunning"),
    ),
    (
        "mod+enter",
        "composer.sendBackground",
        Some("composerFocus && draftThreadRoute"),
    ),
    (
        "mod+alt+enter",
        "composer.sendBackground",
        Some("composerFocus && draftThreadRoute"),
    ),
    (
        "mod+alt+enter",
        "composer.sendAndNewThread",
        Some("composerFocus && !draftThreadRoute"),
    ),
    ("mod+n", "chat.new", Some("!terminalFocus")),
    ("mod+shift+o", "chat.new", Some("!terminalFocus")),
    ("mod+shift+n", "chat.newLocal", Some("!terminalFocus")),
    (
        "mod+alt+n",
        "chat.newWithoutProject",
        Some("!terminalFocus"),
    ),
    (
        "mod+f",
        "chat.find",
        Some("!terminalFocus && !previewFocus"),
    ),
    ("mod+shift+m", "modelPicker.toggle", Some("!terminalFocus")),
    ("mod+shift+h", "composer.host", Some("!terminalFocus")),
    ("mod+shift+e", "composer.effort", Some("!terminalFocus")),
    ("mod+shift+a", "composer.mode", Some("!terminalFocus")),
    ("mod+shift+x", "composer.workspace", Some("!terminalFocus")),
    ("mod+shift+g", "composer.branch", Some("!terminalFocus")),
    (
        "mod+shift+l",
        "composer.previousWorktree",
        Some("!terminalFocus"),
    ),
    (
        "mod+shift+k",
        "pullRequest.copyNumber",
        Some("!terminalFocus"),
    ),
    (
        "mod+shift+arrowup",
        "modelPicker.previousProvider",
        Some("modelPickerOpen"),
    ),
    (
        "mod+shift+arrowdown",
        "modelPicker.nextProvider",
        Some("modelPickerOpen"),
    ),
    ("mod+o", "editor.openFavorite", None),
    ("mod+shift+[", "thread.previous", None),
    ("mod+shift+]", "thread.next", None),
    (
        "mod+shift+c",
        "thread.copyReference",
        Some("!terminalFocus"),
    ),
    ("mod+shift+s", "thread.settle", Some("!terminalFocus")),
    ("mod+shift+p", "thread.pin", Some("!terminalFocus")),
    (
        "mod+z",
        "thread.undo",
        Some("!terminalFocus && !editableFocus"),
    ),
    (
        "mod+1",
        "thread.jump.1",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+2",
        "thread.jump.2",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+3",
        "thread.jump.3",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+4",
        "thread.jump.4",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+5",
        "thread.jump.5",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+6",
        "thread.jump.6",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+7",
        "thread.jump.7",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+8",
        "thread.jump.8",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+9",
        "thread.jump.9",
        Some("!modelPickerOpen && isDesktop"),
    ),
    (
        "mod+1",
        "modelPicker.jump.1",
        Some("modelPickerOpen && isDesktop"),
    ),
    (
        "mod+2",
        "modelPicker.jump.2",
        Some("modelPickerOpen && isDesktop"),
    ),
    (
        "mod+3",
        "modelPicker.jump.3",
        Some("modelPickerOpen && isDesktop"),
    ),
    (
        "mod+4",
        "modelPicker.jump.4",
        Some("modelPickerOpen && isDesktop"),
    ),
    (
        "mod+5",
        "modelPicker.jump.5",
        Some("modelPickerOpen && isDesktop"),
    ),
    (
        "mod+6",
        "modelPicker.jump.6",
        Some("modelPickerOpen && isDesktop"),
    ),
    (
        "mod+7",
        "modelPicker.jump.7",
        Some("modelPickerOpen && isDesktop"),
    ),
    (
        "mod+8",
        "modelPicker.jump.8",
        Some("modelPickerOpen && isDesktop"),
    ),
    (
        "mod+9",
        "modelPicker.jump.9",
        Some("modelPickerOpen && isDesktop"),
    ),
    ("c", "usage.cost", Some("usagePageOpen")),
    ("t", "usage.tokens", Some("usagePageOpen")),
    ("l", "usage.limits", Some("usagePageOpen")),
    ("mod+shift+1", "usage.period.day", Some("usagePageOpen")),
    ("mod+shift+2", "usage.period.week", Some("usagePageOpen")),
    (
        "mod+shift+3",
        "usage.period.month",
        Some("usagePageOpen && !isMac"),
    ),
    (
        "mod+shift+4",
        "usage.period.quarter",
        Some("usagePageOpen && !isMac"),
    ),
    (
        "mod+alt+3",
        "usage.period.month",
        Some("usagePageOpen && isMac"),
    ),
    (
        "mod+alt+4",
        "usage.period.quarter",
        Some("usagePageOpen && isMac"),
    ),
];

/// `DEFAULT_KEYBINDINGS` as rules.
pub fn default_rules() -> Vec<KeybindingRule> {
    DEFAULT_KEYBINDINGS
        .iter()
        .map(|(key, command, when)| KeybindingRule {
            key: (*key).to_owned(),
            command: (*command).to_owned(),
            when: when.map(str::to_owned),
        })
        .collect()
}

pub fn compile_rule(rule: &KeybindingRule) -> Option<ResolvedRule> {
    let shortcut = parse_shortcut(&rule.key)?;
    if let Some(when) = &rule.when {
        let when_ast = parse_when(when)?;
        return Some(ResolvedRule {
            command: rule.command.clone(),
            shortcut,
            when_ast: Some(when_ast),
        });
    }
    Some(ResolvedRule {
        command: rule.command.clone(),
        shortcut,
        when_ast: None,
    })
}

fn keep_last_max(mut rules: Vec<ResolvedRule>) -> Vec<ResolvedRule> {
    if rules.len() > MAX_KEYBINDINGS_COUNT {
        rules.split_off(rules.len() - MAX_KEYBINDINGS_COUNT)
    } else {
        rules
    }
}

pub fn compile_config(rules: &[KeybindingRule]) -> Vec<ResolvedRule> {
    keep_last_max(rules.iter().filter_map(compile_rule).collect())
}

/// `DEFAULT_RESOLVED_KEYBINDINGS`.
pub fn default_resolved() -> Vec<ResolvedRule> {
    compile_config(&default_rules())
}

pub fn merge_with_defaults(custom: &[ResolvedRule]) -> Vec<ResolvedRule> {
    if custom.is_empty() {
        return default_resolved();
    }
    let overridden: HashSet<&str> = custom
        .iter()
        .map(|binding| binding.command.as_str())
        .collect();
    let mut merged: Vec<ResolvedRule> = default_resolved()
        .into_iter()
        .filter(|binding| !overridden.contains(binding.command.as_str()))
        .collect();
    merged.extend_from_slice(custom);
    keep_last_max(merged)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn rule(key: &str, command: &str, when: Option<&str>) -> KeybindingRule {
        KeybindingRule {
            key: key.to_owned(),
            command: command.to_owned(),
            when: when.map(str::to_owned),
        }
    }

    fn resolved_json(rules: &[ResolvedRule]) -> String {
        serde_json::to_string(&rules.iter().map(ResolvedRule::to_json).collect::<Vec<_>>())
            .expect("serializes")
    }

    #[test]
    fn compiles_all_default_keybindings() {
        assert_eq!(default_rules().len(), 92);
        assert_eq!(default_resolved().len(), 92);
        assert_eq!(
            serde_json::to_string(&default_resolved()[0].to_json()).expect("serializes"),
            "{\"command\":\"sidebar.toggle\",\"shortcut\":{\"key\":\"b\",\"metaKey\":false,\"ctrlKey\":false,\"shiftKey\":false,\"altKey\":false,\"modKey\":true}}"
        );
        assert_eq!(
            serde_json::to_string(&default_resolved().last().expect("last").to_json())
                .expect("serializes"),
            "{\"command\":\"usage.period.quarter\",\"shortcut\":{\"key\":\"4\",\"metaKey\":false,\"ctrlKey\":false,\"shiftKey\":false,\"altKey\":true,\"modKey\":true},\"whenAst\":{\"type\":\"and\",\"left\":{\"type\":\"identifier\",\"name\":\"usagePageOpen\"},\"right\":{\"type\":\"identifier\",\"name\":\"isMac\"}}}"
        );
    }

    #[test]
    fn compiles_custom_rules_and_drops_invalid_ones() {
        let compiled = compile_config(&[
            rule("mod+x", "a", None),
            rule("bad+", "b", None),
            rule("k", "c", Some("x")),
        ]);
        assert_eq!(
            resolved_json(&compiled),
            serde_json::to_string(&json!([{
                "command": "a",
                "shortcut": {
                    "key": "x",
                    "metaKey": false,
                    "ctrlKey": false,
                    "shiftKey": false,
                    "altKey": false,
                    "modKey": true
                }
            }, {
                "command": "c",
                "shortcut": {
                    "key": "k",
                    "metaKey": false,
                    "ctrlKey": false,
                    "shiftKey": false,
                    "altKey": false,
                    "modKey": false
                },
                "whenAst": {"type": "identifier", "name": "x"}
            }]))
            .expect("serializes")
        );
        assert_eq!(
            compile_rule(&rule("mod+x", "thread.pin", Some("a &&"))),
            None
        );
    }

    #[test]
    fn keeps_only_the_last_max_keybindings() {
        let rules: Vec<KeybindingRule> = (0..300)
            .map(|index| rule("k", &format!("c.{index}"), None))
            .collect();
        let compiled = compile_config(&rules);
        assert_eq!(compiled.len(), MAX_KEYBINDINGS_COUNT);
        assert_eq!(
            compiled.first().map(|rule| rule.command.as_str()),
            Some("c.44")
        );
        assert_eq!(
            compiled.last().map(|rule| rule.command.as_str()),
            Some("c.299")
        );
    }

    #[test]
    fn merges_custom_rules_with_defaults() {
        assert_eq!(merge_with_defaults(&[]), default_resolved());

        let custom = compile_config(&[rule("mod+shift+y", "sidebar.toggle", None)]);
        let merged = merge_with_defaults(&custom);
        assert_eq!(merged.len(), 92);
        assert_eq!(
            merged
                .iter()
                .filter(|binding| binding.command == "sidebar.toggle")
                .count(),
            1
        );
        let last = merged.last().expect("last");
        assert_eq!(last.command, "sidebar.toggle");
        assert_eq!(last.shortcut.key, "y");
        assert!(last.shortcut.shift_key);
        assert!(last.shortcut.mod_key);

        let custom = compile_config(&[rule("mod+shift+y", "workspace.focusNext", None)]);
        let merged = merge_with_defaults(&custom);
        assert_eq!(merged.len(), 91);
        assert_eq!(
            merged.first().map(|rule| rule.command.as_str()),
            Some("sidebar.toggle")
        );
        assert_eq!(
            merged.last().map(|rule| rule.command.as_str()),
            Some("workspace.focusNext")
        );

        let rules: Vec<KeybindingRule> = (0..300)
            .map(|index| rule("k", &format!("c.{index}"), None))
            .collect();
        let custom = compile_config(&rules[..256]);
        let merged = merge_with_defaults(&custom);
        assert_eq!(merged.len(), 256);
        assert_eq!(
            merged.first().map(|rule| rule.command.as_str()),
            Some("c.0")
        );
        assert_eq!(
            merged.last().map(|rule| rule.command.as_str()),
            Some("c.255")
        );
    }
}
