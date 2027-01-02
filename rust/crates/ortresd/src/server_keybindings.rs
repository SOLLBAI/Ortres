//! `server.upsertKeybinding` and `server.removeKeybinding`: `upsertKeybindingRule` and
//! `removeKeybindingRule` of apps/server/src/keybindings.ts.
//!
//! The file is the only state. Node reads it for its config stream, brings it up to date when it
//! starts, and still writes the changes handed back to it, so a change here holds Node's own lock
//! on it; Node tells its subscribers before it takes that lock back. Whatever is handed back is
//! decided before anything is written.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::FutureExt;
use ortres_protocol::{CauseReason, Failure, Router};
use ortres_shared::atomic_write::write_file_string_atomically;
use serde_json::{Map, Value, json};

use crate::keybinding_shortcut::{Shortcut, parse_shortcut};
use crate::keybinding_when::{WhenNode, parse_when};
use crate::keybindings_config::{
    KeybindingRule, MAX_KEYBINDINGS_COUNT, compile_config, compile_rule, default_rules,
    merge_with_defaults,
};
use crate::keybindings_file::{decode_rule, keybindings_state, read_config_text};
use crate::lenient_json::parse_lenient_json;
use crate::methods::{Deferred, hand_back_because, require_scope};
use crate::node_calls::NodeCalls;
use crate::shared_file_turn::{SharedFiles, StillHeld, take_turn};

pub const UPSERT_KEYBINDING: &str = "server.upsertKeybinding";
pub const REMOVE_KEYBINDING: &str = "server.removeKeybinding";
/// Answered only by the owner of the keybindings in this process, where there is no Node.
pub const KEYBINDINGS_STATE: &str = "keybindingsState";
const SCOPE: &str = "settings:write";

pub fn handles(tag: &str) -> bool {
    matches!(tag, UPSERT_KEYBINDING | REMOVE_KEYBINDING)
}

pub(crate) enum Change {
    Upsert {
        rule: KeybindingRule,
        replace: Option<KeybindingRule>,
    },
    Remove(KeybindingRule),
}

impl Change {
    pub(crate) fn read(tag: &str, payload: &Value) -> Option<Self> {
        let payload = payload.as_object()?;
        let rule = decode_rule(payload)?;
        match tag {
            UPSERT_KEYBINDING => Some(Self::Upsert {
                rule,
                replace: match payload.get("replace") {
                    None => None,
                    Some(replace) => Some(decode_rule(replace.as_object()?)?),
                },
            }),
            REMOVE_KEYBINDING => Some(Self::Remove(rule)),
            _ => None,
        }
    }

    /// The new entries of the file, or `None` when the change does not fit.
    pub(crate) fn apply(&self, entries: Vec<Entry>) -> Option<Vec<Value>> {
        match self {
            Self::Upsert { rule, replace } => upsert(entries, rule, replace.as_ref()),
            Self::Remove(target) => Some(remove(entries, target)),
        }
    }
}

pub(crate) const NO_ROOM: &str =
    "Not enough room to save this shortcut and its inherited shortcuts.";

/// `KeybindingsConfigError`.
pub(crate) fn config_error(path: &Path, detail: &str) -> Value {
    json!({
        "_tag": "KeybindingsConfigParseError",
        "configPath": path.to_string_lossy(),
        "detail": detail,
    })
}

/// `ServerUpsertKeybindingInput` or `ServerRemoveKeybindingInput`; anything they reject goes to
/// Node.
pub fn is_valid_input(tag: &str, payload: &Value) -> bool {
    Change::read(tag, payload).is_some()
}

/// Adds the two methods. `settings_path` lies beside the file they change.
pub fn routes(
    mut router: Router,
    scopes: &[String],
    node: &Arc<NodeCalls>,
    settings_path: &Path,
) -> Router {
    let path = settings_path.with_file_name("keybindings.json");
    for tag in [UPSERT_KEYBINDING, REMOVE_KEYBINDING] {
        let (scopes, node, path) = (scopes.to_vec(), Arc::clone(node), path.clone());
        router = router.unary(tag, move |payload, _| {
            let allowed = require_scope(&scopes, SCOPE);
            let (node, path) = (Arc::clone(&node), path.clone());
            async move {
                allowed?;
                answer(tag, node, path, &payload).await
            }
            .boxed()
        });
    }
    router
}

async fn answer(
    tag: &str,
    node: Arc<NodeCalls>,
    path: PathBuf,
    payload: &Value,
) -> Result<Value, Failure> {
    let change = Change::read(tag, payload).ok_or_else(|| hand_back_because(Deferred::Gate))?;
    if let Some(answer) = node.ask_here(tag, payload) {
        return answer
            .await
            .map_err(|reasons| match reasons.into_iter().next() {
                Some(CauseReason::Fail(error)) => Failure::Fail(error),
                Some(CauseReason::Die(defect)) => Failure::Die(defect),
                _ => Failure::Die(json!("The keybindings did not answer")),
            });
    }
    // A request that is interrupted must not give the lock back in the middle of its write.
    tokio::spawn(async move {
        let turn = take_turn(Some(&node), SharedFiles::Keybindings)
            .await
            .ok_or_else(|| hand_back_because(Deferred::Lease))?;
        let still_held = turn.still_held();
        let answer = tokio::task::spawn_blocking(move || apply(&change, &path, &still_held)).await;
        turn.release().await;
        answer.map_err(|join| Failure::Die(json!(join.to_string())))?
    })
    .await
    .map_err(|join| Failure::Die(json!(join.to_string())))?
}

fn unsupported() -> Failure {
    hand_back_because(Deferred::Unsupported)
}

fn apply(change: &Change, path: &Path, still_held: &StillHeld) -> Result<Value, Failure> {
    let text = read_config_text(path).ok_or_else(unsupported)?;
    let entries = read_entries(text.as_deref()).ok_or_else(unsupported)?;
    let kept_alike = |entry: &Entry| entry.rule.is_some() || is_written_alike(&entry.value);
    if !entries.iter().all(kept_alike) {
        return Err(unsupported());
    }
    let next = change
        .apply(entries)
        .ok_or_else(|| Failure::Fail(config_error(path, NO_ROOM)))?;
    let mut text = serde_json::to_string_pretty(&next).map_err(|_| unsupported())?;
    text.push('\n');
    let state = keybindings_state(Some(&text)).ok_or_else(unsupported)?;
    if !still_held() {
        return Err(hand_back_because(Deferred::Lease));
    }
    // Node may run a failed write again: the same change on its own result changes nothing.
    write_file_string_atomically(path, &text).map_err(|_| hand_back_because(Deferred::Io))?;
    Ok(json!({ "keybindings": state.keybindings_json(), "issues": state.issues }))
}

/// One entry of the file. `rule` is `None` where this build cannot use the entry, which is then
/// written back as it was.
pub(crate) struct Entry {
    value: Value,
    rule: Option<KeybindingRule>,
}

/// `loadWritableCustomKeybindingsConfig`. `None` where Node fails.
pub(crate) fn read_entries(text: Option<&str>) -> Option<Vec<Entry>> {
    let Some(text) = text else {
        return Some(Vec::new());
    };
    let Value::Array(values) = parse_lenient_json(text)? else {
        return None;
    };
    let entries = values
        .into_iter()
        .map(|value| {
            let rule = value
                .as_object()
                .and_then(decode_rule)
                .filter(|rule| compile_rule(rule).is_some());
            match rule {
                Some(rule) => Entry {
                    value: rule_json(&rule),
                    rule: Some(rule),
                },
                None => Entry { value, rule: None },
            }
        })
        .collect();
    Some(entries)
}

/// Whether `JSON.stringify` writes `value` as serde does: JavaScript has its own number format,
/// and lists the keys that look like array indexes first.
fn is_written_alike(value: &Value) -> bool {
    const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
    match value {
        Value::Number(number) => number
            .as_i64()
            .is_some_and(|number| number.unsigned_abs() <= MAX_SAFE_INTEGER),
        Value::Array(values) => values.iter().all(is_written_alike),
        Value::Object(object) => object.iter().all(|(key, value)| {
            key != "__proto__"
                && (key.is_empty() || !key.bytes().all(|byte| byte.is_ascii_digit()))
                && is_written_alike(value)
        }),
        Value::Null | Value::Bool(_) | Value::String(_) => true,
    }
}

pub(crate) fn rule_json(rule: &KeybindingRule) -> Value {
    let mut json = Map::new();
    json.insert("key".to_owned(), json!(rule.key));
    json.insert("command".to_owned(), json!(rule.command));
    if let Some(when) = &rule.when {
        json.insert("when".to_owned(), json!(when));
    }
    Value::Object(json)
}

/// `None` when the change does not fit.
fn upsert(
    entries: Vec<Entry>,
    rule: &KeybindingRule,
    replace: Option<&KeybindingRule>,
) -> Option<Vec<Value>> {
    let siblings = sibling_defaults(&entries, rule, replace);
    let dropped: HashSet<_> = replace.into_iter().chain([rule]).map(identity).collect();
    let mut retained: Vec<Value> = entries
        .into_iter()
        .filter(|entry| {
            !entry
                .rule
                .as_ref()
                .is_some_and(|rule| dropped.contains(&identity(rule)))
        })
        .map(|entry| entry.value)
        .collect();
    let available = MAX_KEYBINDINGS_COUNT - 1;
    if !siblings.is_empty() && retained.len() + siblings.len() > available {
        return None;
    }
    let oldest = retained.len().saturating_sub(available);
    let mut next: Vec<Value> = siblings.iter().map(rule_json).collect();
    next.extend(retained.drain(oldest..));
    next.push(rule_json(rule));
    Some(next)
}

fn remove(entries: Vec<Entry>, target: &KeybindingRule) -> Vec<Value> {
    let target = identity(target);
    entries
        .into_iter()
        .filter(|entry| entry.rule.as_ref().map(identity).as_ref() != Some(&target))
        .map(|entry| entry.value)
        .collect()
}

/// The inherited shortcuts of the rule's command that the user still sees. A saved rule overrides
/// every default of its command, so they are saved with it.
fn sibling_defaults(
    entries: &[Entry],
    rule: &KeybindingRule,
    replace: Option<&KeybindingRule>,
) -> Vec<KeybindingRule> {
    let defaults = default_rules();
    let replaced = replace.map(identity);
    let replaces_default = |replace: &KeybindingRule| {
        replace.command == rule.command
            && defaults
                .iter()
                .any(|entry| Some(identity(entry)) == replaced)
    };
    let custom: Vec<KeybindingRule> = entries
        .iter()
        .filter_map(|entry| entry.rule.clone())
        .collect();
    let overrides_defaults = replace.is_none_or(replaces_default)
        && !custom.iter().any(|entry| entry.command == rule.command)
        && compile_rule(rule).is_some();
    if !overrides_defaults {
        return Vec::new();
    }
    let visible = merge_with_defaults(&compile_config(&custom));
    let own = identity(rule);
    defaults
        .iter()
        .filter(|entry| {
            entry.command == rule.command
                && Some(identity(entry)) != replaced
                && identity(entry) != own
                && compile_rule(entry).is_some_and(|resolved| visible.contains(&resolved))
        })
        .cloned()
        .collect()
}

/// `keybindingRuleIdentity`: spellings of one shortcut are one rule.
pub(crate) fn identity(rule: &KeybindingRule) -> (String, String, Option<String>) {
    let key = parse_shortcut(&rule.key)
        .and_then(|shortcut| encode_shortcut(&shortcut))
        .unwrap_or_else(|| rule.key.clone());
    let when = rule
        .when
        .as_ref()
        .map(|when| parse_when(when).map_or_else(|| when.clone(), |ast| encode_when(&ast)));
    (rule.command.clone(), key, when)
}

pub(crate) fn encode_shortcut(shortcut: &Shortcut) -> Option<String> {
    if shortcut.key.is_empty() || (shortcut.key != "+" && shortcut.key.contains('+')) {
        return None;
    }
    let modifiers = [
        (shortcut.mod_key, "mod"),
        (shortcut.meta_key, "meta"),
        (shortcut.ctrl_key, "ctrl"),
        (shortcut.alt_key, "alt"),
        (shortcut.shift_key, "shift"),
    ];
    let key: &str = if shortcut.key == " " {
        "space"
    } else {
        &shortcut.key
    };
    let parts: Vec<&str> = modifiers
        .into_iter()
        .filter_map(|(pressed, name)| pressed.then_some(name))
        .chain([key])
        .collect();
    Some(parts.join("+"))
}

fn encode_when(node: &WhenNode) -> String {
    match node {
        WhenNode::Identifier(name) => name.clone(),
        WhenNode::Not(node) => format!("!({})", encode_when(node)),
        WhenNode::And(left, right) => format!("({} && {})", encode_when(left), encode_when(right)),
        WhenNode::Or(left, right) => format!("({} || {})", encode_when(left), encode_when(right)),
    }
}

#[cfg(test)]
#[path = "server_keybindings_tests.rs"]
mod tests;
