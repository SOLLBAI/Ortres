//! `Keybindings` (apps/server/src/keybindings.ts) for a home no Node server writes to: the one owner
//! of `keybindings.json`, which it brings up to date with the defaults when it starts.
//!
//! What is wrong with an entry is in its own words where Node shows those of its schema library.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::Context as _;
use futures::{FutureExt as _, StreamExt as _};
use ortres_protocol::CauseReason;
use ortres_shared::atomic_write::write_file_string_atomically;
use ortres_shared::js_json;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::settings::{DEBOUNCE, watched};
use crate::keybinding_shortcut::parse_shortcut;
use crate::keybindings_config::{
    KeybindingRule, MAX_KEYBINDINGS_COUNT, compile_config, compile_rule, default_rules,
    merge_with_defaults,
};
use crate::keybindings_file::{KeybindingsState, decode_rule};
use crate::lenient_json::parse_lenient_json;
use crate::node_calls::AnswerHere;
use crate::server_keybindings::{
    Change, KEYBINDINGS_STATE, NO_ROOM, config_error, encode_shortcut, handles, identity,
    read_entries, rule_json,
};
use crate::watch_directory_replacements::AbortOnDrop;

/// `LATE_DEFAULT_KEYBINDINGS`: a default a file of an older server gets once, when it still has the
/// one it came to stand beside.
struct LateDefault {
    id: &'static str,
    alongside_key: &'static str,
    alongside_when: &'static str,
    key: &'static str,
    command: &'static str,
    when: &'static str,
    replace_alongside_when: Option<&'static str>,
}

static LATE_DEFAULTS: [LateDefault; 3] = [
    LateDefault {
        id: "composer.sendBackground:mod+enter",
        alongside_key: "mod+alt+enter",
        alongside_when: "composerFocus && draftThreadRoute",
        key: "mod+enter",
        command: "composer.sendBackground",
        when: "composerFocus && draftThreadRoute",
        replace_alongside_when: None,
    },
    // Saved configs keep the old Cmd+Shift+3/4 defaults, which macOS takes for screenshots; they
    // would also outrank the new Mac rule as the shortcut the Usage page shows.
    LateDefault {
        id: "usage.period.month:mod+alt+3",
        alongside_key: "mod+shift+3",
        alongside_when: "usagePageOpen",
        key: "mod+alt+3",
        command: "usage.period.month",
        when: "usagePageOpen && isMac",
        replace_alongside_when: Some("usagePageOpen && !isMac"),
    },
    LateDefault {
        id: "usage.period.quarter:mod+alt+4",
        alongside_key: "mod+shift+4",
        alongside_when: "usagePageOpen",
        key: "mod+alt+4",
        command: "usage.period.quarter",
        when: "usagePageOpen && isMac",
        replace_alongside_when: Some("usagePageOpen && !isMac"),
    },
];

impl LateDefault {
    fn rule(&self, key: &str, when: &str) -> KeybindingRule {
        KeybindingRule {
            key: key.to_owned(),
            command: self.command.to_owned(),
            when: Some(when.to_owned()),
        }
    }

    fn alongside(&self) -> KeybindingRule {
        self.rule(self.alongside_key, self.alongside_when)
    }

    fn new_rule(&self) -> KeybindingRule {
        self.rule(self.key, self.when)
    }

    fn replacement(&self) -> Option<KeybindingRule> {
        self.replace_alongside_when
            .map(|when| self.rule(self.alongside_key, when))
    }
}

struct Owner {
    path: PathBuf,
    /// What the subscribers know. Locked for the whole of each read and write.
    told: Mutex<Option<Arc<KeybindingsState>>>,
    changes: watch::Sender<Option<Arc<KeybindingsState>>>,
}

/// `Err` holds the `detail` of a `KeybindingsConfigError`.
type Outcome<T> = Result<T, &'static str>;

/// The rules of a file this server can use, and what is wrong with the others.
fn read_rules(text: Option<&str>) -> (Vec<KeybindingRule>, Vec<Value>) {
    let Some(text) = text else {
        return (Vec::new(), Vec::new());
    };
    let malformed = |detail: &str| {
        let message = format!("expected JSON array (SchemaError: {detail})");
        json!({ "kind": "keybindings.malformed-config", "message": message })
    };
    let entries = match parse_lenient_json(text) {
        Some(Value::Array(entries)) => entries,
        Some(_) => return (Vec::new(), vec![malformed("Expected array")]),
        None => return (Vec::new(), vec![malformed("Expected a valid JSON string")]),
    };
    let mut rules = Vec::new();
    let mut issues = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let read = entry
            .as_object()
            .ok_or("SchemaError: Expected object")
            .and_then(|entry| {
                decode_rule(entry).ok_or("Unknown command, or an invalid key or when")
            })
            .and_then(|rule| {
                let usable = compile_rule(&rule).is_some();
                usable
                    .then_some(rule)
                    .ok_or("SchemaError: Invalid keybinding rule")
            });
        match read {
            Ok(rule) => rules.push(rule),
            Err(message) => issues.push(json!({
                "kind": "keybindings.invalid-entry",
                "index": index,
                "message": message,
            })),
        }
    }
    (rules, issues)
}

/// `hasSameShortcutContext`.
fn takes_same_place(left: &KeybindingRule, right: &KeybindingRule) -> bool {
    let place = |rule: &KeybindingRule| {
        let shortcut = encode_shortcut(&parse_shortcut(&rule.key)?)?;
        Some((shortcut, rule.when.clone().unwrap_or_default()))
    };
    place(left).is_some_and(|left| Some(left) == place(right))
}

/// The defaults `custom` lacks, and the late ones among `pending` that it should get.
fn missing_defaults(
    custom: &[KeybindingRule],
    pending: &[&LateDefault],
) -> (Vec<KeybindingRule>, Vec<KeybindingRule>) {
    let commands: HashSet<&str> = custom.iter().map(|rule| rule.command.as_str()).collect();
    let taken = |rule: &KeybindingRule| custom.iter().any(|entry| takes_same_place(entry, rule));
    let holds = |rule: &KeybindingRule| {
        let wanted = identity(rule);
        custom.iter().any(|entry| identity(entry) == wanted)
    };
    let missing = default_rules()
        .into_iter()
        .filter(|rule| !commands.contains(rule.command.as_str()) && !taken(rule))
        .collect();
    let late = pending
        .iter()
        .filter(|late| {
            let rule = late.new_rule();
            holds(&late.alongside()) && !taken(&rule) && !holds(&late.rule(late.key, "false"))
        })
        .map(|late| late.new_rule())
        .collect();
    (missing, late)
}

impl Owner {
    fn told(&self) -> MutexGuard<'_, Option<Arc<KeybindingsState>>> {
        self.told.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read_text(&self) -> Outcome<Option<String>> {
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
                Ok(Some(text.to_owned()))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err("failed to read keybindings config"),
        }
    }

    fn write(&self, entries: Vec<Value>) -> Outcome<()> {
        let failed = "failed to write keybindings config";
        let entries = js_json::in_key_order(&Value::Array(entries));
        let text = js_json::stringify_pretty(&entries).map_err(|_| failed)?;
        write_file_string_atomically(&self.path, &format!("{text}\n")).map_err(|_| failed)
    }

    fn read_state(&self) -> Outcome<Arc<KeybindingsState>> {
        let (rules, issues) = read_rules(self.read_text()?.as_deref());
        Ok(Arc::new(KeybindingsState {
            keybindings: merge_with_defaults(&compile_config(&rules)),
            issues,
        }))
    }

    /// `syncDefaultKeybindingsOnStartup`.
    fn add_missing_defaults(&self) -> Outcome<()> {
        let applied_path = self.path.with_file_name("keybindings-migrations");
        let applied = std::fs::read(&applied_path).unwrap_or_default();
        let applied = String::from_utf8_lossy(&applied).into_owned();
        let mut applied: Vec<&str> = applied.split('\n').filter(|id| !id.is_empty()).collect();
        let pending: Vec<&LateDefault> = LATE_DEFAULTS
            .iter()
            .filter(|late| !applied.contains(&late.id))
            .collect();

        let mut skipped = Vec::new();
        if let Some(text) = self.read_text()? {
            let (custom, issues) = read_rules(Some(&text));
            if !issues.is_empty() {
                tracing::warn!("the defaults are not added to keybindings with issues");
                return Ok(());
            }
            let (mut missing, late) = missing_defaults(&custom, &pending);
            let defaults = missing.len();
            missing.extend(late);
            let room = MAX_KEYBINDINGS_COUNT.saturating_sub(custom.len());
            // An equal rule among the plain defaults does not keep a late one open.
            skipped = missing.split_off(room.clamp(defaults, missing.len()));
            missing.truncate(room);
            if !missing.is_empty() {
                let appended_late: Vec<&LateDefault> = pending
                    .iter()
                    .copied()
                    .filter(|late| missing.iter().any(|rule| rule == &late.new_rule()))
                    .collect();
                let updated_custom: Vec<KeybindingRule> = custom
                    .into_iter()
                    .map(|entry| {
                        appended_late
                            .iter()
                            .find_map(|late| {
                                let replacement = late.replacement()?;
                                (identity(&entry) == identity(&late.alongside()))
                                    .then_some(replacement)
                            })
                            .unwrap_or(entry)
                    })
                    .collect();
                // Before the rules of the user, so that those win where conditions overlap.
                self.write(
                    missing
                        .iter()
                        .chain(&updated_custom)
                        .map(rule_json)
                        .collect(),
                )?;
            }
        } else {
            self.write(default_rules().iter().map(rule_json).collect())?;
        }

        let settled = pending
            .iter()
            .filter(|late| !skipped.contains(&late.new_rule()))
            .map(|late| late.id);
        let before = applied.len();
        applied.extend(settled);
        if applied.len() == before {
            return Ok(());
        }
        let mut seen = HashSet::new();
        applied.retain(|id| seen.insert(*id));
        write_file_string_atomically(&applied_path, &format!("{}\n", applied.join("\n")))
            .map_err(|_| "failed to record keybinding migrations")
    }

    fn tell(&self, told: &mut Option<Arc<KeybindingsState>>, state: &Arc<KeybindingsState>) {
        *told = Some(Arc::clone(state));
        self.changes.send_replace(Some(Arc::clone(state)));
    }

    fn start(&self) -> Outcome<()> {
        let mut told = self.told();
        self.add_missing_defaults()?;
        *told = Some(self.read_state()?);
        Ok(())
    }

    /// `loadConfigState`: as the subscribers know it, which an edit reaches once it is read.
    fn current(&self) -> Outcome<Arc<KeybindingsState>> {
        let mut told = self.told();
        if let Some(state) = &*told {
            return Ok(Arc::clone(state));
        }
        let state = self.read_state()?;
        *told = Some(Arc::clone(&state));
        Ok(state)
    }

    /// `upsertKeybindingRule` and `removeKeybindingRule`.
    fn change(&self, change: &Change) -> Outcome<Arc<KeybindingsState>> {
        let mut told = self.told();
        let unreadable = "expected JSON array";
        let text = self.read_text().map_err(|_| unreadable)?;
        let entries = read_entries(text.as_deref()).ok_or(unreadable)?;
        self.write(change.apply(entries).ok_or(NO_ROOM)?)?;
        let state = self.read_state()?;
        self.tell(&mut told, &state);
        Ok(state)
    }

    /// `revalidateInTurn`.
    fn read_outside_edit(&self) -> Outcome<()> {
        let mut told = self.told();
        let state = self.read_state()?;
        if told.as_ref() != Some(&state) {
            self.tell(&mut told, &state);
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Keybindings(Arc<Owner>);

impl Keybindings {
    pub fn of(path: PathBuf) -> Self {
        Self(Arc::new(Owner {
            path,
            told: Mutex::default(),
            changes: watch::Sender::new(None),
        }))
    }

    /// Changes from now on. Of several in quick succession only the last is seen.
    pub fn changes(&self) -> watch::Receiver<Option<Arc<KeybindingsState>>> {
        self.0.changes.subscribe()
    }

    /// On a thread of its own, where a caller that goes away does not end a write halfway.
    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Owner) -> Outcome<T> + Send + 'static,
    ) -> Outcome<T> {
        let owner = Arc::clone(&self.0);
        tokio::task::spawn_blocking(move || work(&owner))
            .await
            .unwrap_or(Err("the change did not end"))
    }

    /// Adds the missing defaults, and follows edits from outside until the watch is dropped.
    pub async fn start(&self) -> anyhow::Result<AbortOnDrop> {
        let path: &Path = &self.0.path;
        let mut events = watched(path).await;
        self.run(Owner::start)
            .await
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("could not prepare {}", path.display()))?;
        let keybindings = self.clone();
        Ok(AbortOnDrop(tokio::spawn(async move {
            while events.next().await.is_some() {
                while let Ok(Some(())) = tokio::time::timeout(DEBOUNCE, events.next()).await {}
                if let Err(error) = keybindings.run(Owner::read_outside_edit).await {
                    tracing::warn!(error, "failed to read the edited keybindings");
                }
            }
        })))
    }

    /// Answers the two methods that change a shortcut, in place of the part that needs Node's lock,
    /// and [`KEYBINDINGS_STATE`].
    pub fn answer_here(&self) -> AnswerHere {
        let keybindings = self.clone();
        Box::new(move |tag, payload| {
            let change = if tag == KEYBINDINGS_STATE {
                None
            } else if handles(tag) {
                Some(Change::read(tag, payload)?)
            } else {
                return None;
            };
            let keybindings = keybindings.clone();
            let answer = async move {
                let state = keybindings.run(move |owner| match &change {
                    None => owner.current(),
                    Some(change) => owner.change(change),
                });
                state
                    .await
                    .map(|state| {
                        json!({ "keybindings": state.keybindings_json(), "issues": state.issues })
                    })
                    .map_err(|detail| {
                        vec![CauseReason::Fail(config_error(&keybindings.0.path, detail))]
                    })
            };
            Some(answer.boxed())
        })
    }
}

#[cfg(test)]
#[path = "keybindings_tests.rs"]
mod tests;
