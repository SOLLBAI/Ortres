#![allow(dead_code)]
use crate::keybindings_config::{
    KeybindingRule, ResolvedRule, compile_config, compile_rule, merge_with_defaults,
};
use crate::lenient_json::parse_lenient_json;
use serde_json::Value;
use std::path::Path;

#[derive(Debug, Clone, PartialEq)]
pub struct KeybindingsState {
    pub keybindings: Vec<ResolvedRule>,
    pub issues: Vec<Value>,
}

impl KeybindingsState {
    pub fn keybindings_json(&self) -> Value {
        let arr: Vec<Value> = self.keybindings.iter().map(|r| r.to_json()).collect();
        Value::Array(arr)
    }
}

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

const STATIC_COMMANDS: &[&str] = &[
    "workspace.focusNext",
    "workspace.focusPrevious",
    "sidebar.toggle",
    "navigation.back",
    "navigation.forward",
    "terminal.toggle",
    "terminal.split",
    "terminal.splitVertical",
    "terminal.new",
    "terminal.close",
    "rightPanel.toggle",
    "rightPanel.new",
    "threadPanel.toggle",
    "rightPanel.toggleMaximized",
    "rightPanel.close",
    "view.reopenClosed",
    "pullRequest.copyNumber",
    "diff.toggle",
    "issues.open",
    "preview.toggle",
    "preview.refresh",
    "preview.focusUrl",
    "preview.zoomIn",
    "preview.zoomOut",
    "preview.resetZoom",
    "preview.find",
    "commandPalette.toggle",
    "filePicker.toggle",
    "projectSearch.toggle",
    "usage.open",
    "theme.select",
    "appearance.cycle",
    "themeEditor.toggle",
    "composer.stash",
    "composer.sendAlternate",
    "composer.sendBackground",
    "composer.sendAndNewThread",
    "composer.dictation",
    "composer.host",
    "composer.cycleHost",
    "composer.effort",
    "composer.increaseEffort",
    "composer.decreaseEffort",
    "composer.mode",
    "composer.workspace",
    "composer.previousWorktree",
    "composer.branch",
    "chat.new",
    "chat.newLocal",
    "chat.newWithoutProject",
    "chat.find",
    "editor.openFavorite",
    "usage.cost",
    "usage.tokens",
    "usage.limits",
    "usage.period.day",
    "usage.period.week",
    "usage.period.month",
    "usage.period.quarter",
    "modelPicker.toggle",
    "modelPicker.previousProvider",
    "modelPicker.nextProvider",
    "modelPicker.jump.1",
    "modelPicker.jump.2",
    "modelPicker.jump.3",
    "modelPicker.jump.4",
    "modelPicker.jump.5",
    "modelPicker.jump.6",
    "modelPicker.jump.7",
    "modelPicker.jump.8",
    "modelPicker.jump.9",
    "thread.stop",
    "thread.steerQueuedMessage",
    "thread.editQueuedMessage",
    "thread.previous",
    "thread.next",
    "thread.copyReference",
    "thread.settle",
    "thread.pin",
    "thread.regenerateTitle",
    "thread.undo",
    "thread.jump.1",
    "thread.jump.2",
    "thread.jump.3",
    "thread.jump.4",
    "thread.jump.5",
    "thread.jump.6",
    "thread.jump.7",
    "thread.jump.8",
    "thread.jump.9",
];

fn is_script_command(cmd: &str) -> bool {
    if !cmd.starts_with("script.") || !cmd.ends_with(".run") {
        return false;
    }
    let inner = &cmd["script.".len()..cmd.len() - ".run".len()];
    if inner.is_empty() || inner.len() > 24 {
        return false;
    }
    let mut chars = inner.chars();
    let first = match chars.next() {
        Some(c) => c,
        None => return false,
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    for c in chars {
        if !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
            return false;
        }
    }
    true
}

fn is_valid_command(cmd: &str) -> bool {
    if STATIC_COMMANDS.contains(&cmd) {
        return true;
    }
    is_script_command(cmd)
}

pub fn keybindings_state(contents: Option<&str>) -> Option<KeybindingsState> {
    let Some(text) = contents else {
        return Some(KeybindingsState {
            keybindings: merge_with_defaults(&[]),
            issues: vec![],
        });
    };

    let parsed = parse_lenient_json(text)?;
    let arr = match parsed {
        Value::Array(a) => a,
        Value::Object(_) => {
            return Some(KeybindingsState {
                keybindings: merge_with_defaults(&[]),
                issues: vec![
                    serde_json::json!({"kind":"keybindings.malformed-config","message":"expected JSON array (SchemaError: Expected array)"}),
                ],
            });
        }
        _ => return None,
    };

    let mut kept_rules: Vec<KeybindingRule> = Vec::new();
    let mut issues: Vec<Value> = Vec::new();

    for (index, entry) in arr.into_iter().enumerate() {
        let obj = match entry {
            Value::Object(o) => o,
            _ => {
                issues.push(serde_json::json!({"kind":"keybindings.invalid-entry","message":"SchemaError: Expected object","index":index}));
                continue;
            }
        };

        // Decode KeybindingRule: keys other than key, command, when ignored
        let key_val = obj.get("key");
        let command_val = obj.get("command");
        let when_val = obj.get("when");

        // key: string, trim, 1..=64 utf16
        let key_str = match key_val {
            Some(Value::String(s)) => s,
            _ => return None,
        };
        let key_trimmed = js_trim(key_str);
        if utf16_len(key_trimmed) == 0 || utf16_len(key_trimmed) > 64 {
            return None;
        }

        // command: string, not trimmed, valid per is_valid_command
        let command_str = match command_val {
            Some(Value::String(s)) => s.as_str(),
            _ => return None,
        };
        if !is_valid_command(command_str) {
            return None;
        }

        // when: missing -> None, present string trimmed 1..=256, null -> failure
        let when_opt: Option<String> = match when_val {
            None => None,
            Some(Value::String(s)) => {
                let t = js_trim(s);
                if utf16_len(t) == 0 || utf16_len(t) > 256 {
                    return None;
                }
                Some(t.to_owned())
            }
            Some(_) => return None,
        };

        let rule = KeybindingRule {
            key: key_trimmed.to_owned(),
            command: command_str.to_owned(),
            when: when_opt,
        };

        if compile_rule(&rule).is_none() {
            issues.push(serde_json::json!({"kind":"keybindings.invalid-entry","message":"SchemaError: Invalid keybinding rule","index":index}));
            continue;
        }

        kept_rules.push(rule);
    }

    Some(KeybindingsState {
        keybindings: merge_with_defaults(&compile_config(&kept_rules)),
        issues,
    })
}

pub fn read_keybindings_state(path: &Path) -> Option<KeybindingsState> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return keybindings_state(None);
        }
        Err(_) => return None,
    };
    let text = match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(_) => return None,
    };
    let stripped = if text.starts_with('\u{feff}') {
        &text['\u{feff}'.len_utf8()..]
    } else {
        &text
    };
    keybindings_state(Some(stripped))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, unused_imports)]
mod tests {
    use super::*;
    use serde_json::json;

    const DEFAULT_FIRST: &str = r#"{"command":"sidebar.toggle","shortcut":{"key":"b","metaKey":false,"ctrlKey":false,"shiftKey":false,"altKey":false,"modKey":true}}"#;
    const DEFAULT_LAST: &str = r#"{"command":"usage.period.quarter","shortcut":{"key":"4","metaKey":false,"ctrlKey":false,"shiftKey":true,"altKey":false,"modKey":true},"whenAst":{"type":"identifier","name":"usagePageOpen"}}"#;

    fn first_last(state: &KeybindingsState) -> (String, String) {
        let json = state.keybindings_json();
        let arr = json.as_array().unwrap();
        let first = serde_json::to_string(&arr[0]).unwrap();
        let last = serde_json::to_string(&arr[arr.len() - 1]).unwrap();
        (first, last)
    }

    #[test]
    fn cases() {
        // 1 None and []
        let s1 = keybindings_state(None).unwrap();
        assert_eq!(s1.keybindings.len(), 89);
        let (f, l) = first_last(&s1);
        assert_eq!(f, DEFAULT_FIRST);
        assert_eq!(l, DEFAULT_LAST);
        assert!(s1.issues.is_empty());

        let s1b = keybindings_state(Some("[]")).unwrap();
        assert_eq!(s1b.keybindings.len(), 89);
        let (f, l) = first_last(&s1b);
        assert_eq!(f, DEFAULT_FIRST);
        assert_eq!(l, DEFAULT_LAST);
        assert!(s1b.issues.is_empty());

        // 2
        let s2 = keybindings_state(Some(
            r#"[{"key":" mod+shift+y ","command":"sidebar.toggle","x":1}]"#,
        ))
        .unwrap();
        assert_eq!(s2.keybindings.len(), 89);
        let (f, l) = first_last(&s2);
        assert_eq!(
            f,
            r#"{"command":"workspace.focusNext","shortcut":{"key":"f6","metaKey":false,"ctrlKey":false,"shiftKey":false,"altKey":false,"modKey":false}}"#
        );
        assert_eq!(
            l,
            r#"{"command":"sidebar.toggle","shortcut":{"key":"y","metaKey":false,"ctrlKey":false,"shiftKey":true,"altKey":false,"modKey":true}}"#
        );
        assert!(s2.issues.is_empty());

        // 3
        let s3 = keybindings_state(Some("// c\n[{\"key\":\"mod+k\",\"command\":\"script.my-dev.run\",\"when\":\" a && !b \",},]")).unwrap();
        assert_eq!(s3.keybindings.len(), 90);
        let (f, l) = first_last(&s3);
        assert_eq!(f, DEFAULT_FIRST);
        assert_eq!(
            l,
            r#"{"command":"script.my-dev.run","shortcut":{"key":"k","metaKey":false,"ctrlKey":false,"shiftKey":false,"altKey":false,"modKey":true},"whenAst":{"type":"and","left":{"type":"identifier","name":"a"},"right":{"type":"not","node":{"type":"identifier","name":"b"}}}}"#
        );
        assert!(s3.issues.is_empty());

        // 4
        let s4 = keybindings_state(Some(r#"[null,[1],5,{"key":"k","command":"chat.new","when":"a &&"},{"key":" mod+j ","command":"chat.find","when":" x "}]"#)).unwrap();
        assert_eq!(s4.keybindings.len(), 89);
        let (f, l) = first_last(&s4);
        assert_eq!(f, DEFAULT_FIRST);
        assert_eq!(
            l,
            r#"{"command":"chat.find","shortcut":{"key":"j","metaKey":false,"ctrlKey":false,"shiftKey":false,"altKey":false,"modKey":true},"whenAst":{"type":"identifier","name":"x"}}"#
        );
        assert_eq!(
            serde_json::to_string(&Value::Array(s4.issues)).unwrap(),
            r#"[{"kind":"keybindings.invalid-entry","message":"SchemaError: Expected object","index":0},{"kind":"keybindings.invalid-entry","message":"SchemaError: Expected object","index":1},{"kind":"keybindings.invalid-entry","message":"SchemaError: Expected object","index":2},{"kind":"keybindings.invalid-entry","message":"SchemaError: Invalid keybinding rule","index":3}]"#
        );

        // 5
        let s5 = keybindings_state(Some("{}")).unwrap();
        assert_eq!(s5.keybindings.len(), 89);
        assert_eq!(
            serde_json::to_string(&Value::Array(s5.issues)).unwrap(),
            r#"[{"kind":"keybindings.malformed-config","message":"expected JSON array (SchemaError: Expected array)"}]"#
        );

        // 6 24-char id
        let s6 = keybindings_state(Some(
            r#"[{"key":"k","command":"script.aaaaaaaaaaaaaaaaaaaaaaaa.run"}]"#,
        ))
        .unwrap();
        assert_eq!(s6.keybindings.len(), 90);
        let (_, l) = first_last(&s6);
        assert!(l.contains("script.aaaaaaaaaaaaaaaaaaaaaaaa.run"));
        assert!(s6.issues.is_empty());

        // 7 invalid rule
        let s7 = keybindings_state(Some(r#"[{"key":"mod+","command":"chat.new"}]"#)).unwrap();
        assert_eq!(s7.keybindings.len(), 89);
        assert_eq!(
            serde_json::to_string(&Value::Array(s7.issues)).unwrap(),
            r#"[{"kind":"keybindings.invalid-entry","message":"SchemaError: Invalid keybinding rule","index":0}]"#
        );

        // 8 None cases
        assert!(keybindings_state(Some(r#"[{"key":"mod+k","command":"nope"}]"#)).is_none());
        assert!(keybindings_state(Some(r#"[{"key":"  ","command":"chat.new"}]"#)).is_none());
        assert!(
            keybindings_state(Some(r#"[{"key":"k","command":"chat.new","when":null}]"#)).is_none()
        );
        assert!(
            keybindings_state(Some(
                r#"[{"key":"k","command":"script.aaaaaaaaaaaaaaaaaaaaaaaaa.run"}]"#
            ))
            .is_none()
        );
        assert!(keybindings_state(Some(r#"[{"key":"k","command":"script.Dev.run"}]"#)).is_none());
        assert!(keybindings_state(Some("[{]")).is_none());
        assert!(keybindings_state(Some("\"\"")).is_none());
        assert!(keybindings_state(Some("\"  \\n \"")).is_none());

        // 9 read file with tempfile
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.json");
        let s_missing = read_keybindings_state(&missing).unwrap();
        assert_eq!(s_missing.keybindings.len(), 89);

        let bom_path = dir.path().join("bom.json");
        std::fs::write(&bom_path, "\u{feff}[]").unwrap();
        let s_bom = read_keybindings_state(&bom_path).unwrap();
        assert_eq!(s_bom.keybindings.len(), 89);
        assert!(s_bom.issues.is_empty());

        let bad_path = dir.path().join("bad.bin");
        std::fs::write(&bad_path, [0xffu8]).unwrap();
        assert!(read_keybindings_state(&bad_path).is_none());
    }
}
