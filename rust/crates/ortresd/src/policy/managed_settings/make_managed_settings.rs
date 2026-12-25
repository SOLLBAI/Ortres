#![allow(dead_code)]
//! `apps/server/src/policy/managedSettings.ts` part 2: `ManagedSettings`, `unmanagedSettings`,
//! `listManageableSettings` and `makeManagedSettings`.
//!
//! The TypeScript keeps the result of `applyLocks` per settings object; JSON values have no
//! identity to key that on, so each call computes it.

use ortres_shared::js_text::locale_compare;
use serde_json::{Map, Value};

use super::*;
use crate::server_settings_codec::schema::{Field, Presence, Schema};
use crate::server_settings_codec::{
    decode_server_settings, default_server_settings, encode_server_settings, server_settings_fields,
};
use crate::settings_secrets::{SecretValue, map_settings_secrets};

/// What `Schema.encodeSync` and `Schema.decodeUnknownSync` throw for settings the server holds.
const NOT_SERVER_SETTINGS: &str = "the settings do not match the ServerSettings schema";

fn encode(settings: &Value) -> Result<Value, String> {
    encode_server_settings(settings).ok_or_else(|| NOT_SERVER_SETTINGS.to_string())
}

fn decode(encoded: &Value) -> Result<Value, String> {
    decode_server_settings(encoded).ok_or_else(|| NOT_SERVER_SETTINGS.to_string())
}

/// What `vetWrite` answers.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingsWriteVerdict {
    Allowed { settings: Value },
    Locked { path: String },
}

/// `ManagedSettings`: how a policy's `settings` shape the server's settings. Policy values are
/// never written to the user's settings file: defaults fill keys the file leaves out, and locks
/// are laid over the result on every read, so removing the policy brings the user's own settings
/// back.
#[derive(Debug, Clone)]
pub struct ManagedSettings {
    /// Built-in defaults with the policy's defaults applied; the settings file omits values equal
    /// to these.
    pub defaults: Value,
    pub locked_paths: Vec<String>,
    default_entries: Vec<Entry>,
    defaults_tree: Value,
    locks: Vec<Lock>,
    max_runtime_mode: Option<RuntimeMode>,
}

/// `unmanagedSettings`.
pub fn unmanaged_settings() -> ManagedSettings {
    ManagedSettings {
        defaults: default_server_settings().clone(),
        locked_paths: Vec::new(),
        default_entries: Vec::new(),
        defaults_tree: Value::Object(Map::new()),
        locks: Vec::new(),
        max_runtime_mode: None,
    }
}

fn entry_of(lock: &Lock) -> Entry {
    Entry {
        path: lock.path.clone(),
        segments: lock.segments.clone(),
        value: lock.value.clone(),
    }
}

impl ManagedSettings {
    /// `withDefaults`: fill policy defaults into a parsed settings file before it is decoded.
    pub fn with_defaults(&self, persisted: &Value) -> Value {
        fill_missing(persisted, &self.without_legacy_choices(persisted))
    }

    /// A file from before a setting replaced its legacy key holds the user's choice in that key,
    /// which a default for the new setting would otherwise override.
    fn without_legacy_choices(&self, persisted: &Value) -> Value {
        let mut kept = self.defaults_tree.clone();
        if let (Some(kept), Some(persisted)) = (kept.as_object_mut(), persisted.as_object()) {
            for (legacy, source) in DERIVED_FROM {
                if persisted.contains_key(legacy) && !persisted.contains_key(source) {
                    kept.shift_remove(source);
                }
            }
        }
        kept
    }

    /// `applyLocks`: lay locked values over settings, including inside each project's overrides,
    /// and lower default runtime modes above the policy's ceiling to it.
    pub fn apply_locks(&self, current: &Value) -> Result<Value, String> {
        let mut settings = current.clone();
        if !self.locks.is_empty() {
            let mut tree = encode(current)?;
            for lock in &self.locks {
                for target in lock_targets(&tree, &entry_of(lock)) {
                    tree = set_path(&tree, &target, Some(&lock.value));
                }
            }
            settings = decode(&tree)?;
        }
        if self
            .locked_paths
            .iter()
            .any(|path| path == "idleCompaction")
        {
            settings = sync_idle_compaction(settings);
        }
        Ok(match self.max_runtime_mode {
            Some(ceiling) => clamp_default_runtime_modes(settings, ceiling),
            None => settings,
        })
    }

    /// `vetWrite`: vet a write from `current` to `next`. It is refused when it tries to move a
    /// locked path off its locked value, whether set in `patch` or changed by another route such
    /// as a legacy patch key. An allowed write keeps the user's stored values at locked paths, so
    /// a client re-sending the locked value does not overwrite what applies once the policy is
    /// gone.
    pub fn vet_write(
        &self,
        current: &Value,
        next: &Value,
        patch: &Value,
    ) -> Result<SettingsWriteVerdict, String> {
        if self.locks.is_empty() {
            let settings = next.clone();
            return Ok(SettingsWriteVerdict::Allowed { settings });
        }
        let before = encode(current)?;
        let after = encode(next)?;
        let changed = self.locks.iter().find(|lock| {
            let entry = entry_of(lock);
            // Re-sending a stored value the lock overrides changes nothing on disk, but it is
            // still an attempt to change what the user sees.
            let patched = lock_targets(patch, &entry).iter().any(|target| {
                get_path(patch, target)
                    .is_some_and(|value| !matches_lock(value, &lock.decoded_value))
            });
            // Removing a project's override of a locked key is harmless; the lock applies either
            // way.
            patched
                || lock_targets(&after, &entry).iter().any(|target| {
                    get_path(&after, target).is_some_and(|value| {
                        let kept = get_path(&before, target)
                            .is_some_and(|before| json_equal(value, before));
                        !kept && !matches_lock(value, &lock.value)
                    })
                })
        });
        if let Some(lock) = changed {
            let path = lock.path.clone();
            return Ok(SettingsWriteVerdict::Locked { path });
        }
        let mut kept = after;
        for lock in &self.locks {
            for target in lock_targets(&kept, &entry_of(lock)) {
                // A parent the write adds holds the locked value already; removing only the locked
                // key inside it would leave a partial object.
                let added =
                    (1..target.len()).any(|length| get_path(&before, &target[..length]).is_none());
                if !added {
                    kept = set_path(&kept, &target, get_path(&before, &target));
                }
            }
        }
        let settings = decode(&kept)?;
        Ok(SettingsWriteVerdict::Allowed { settings })
    }

    /// Whether `keepStored` is defined: without policy defaults, writers can skip reading the
    /// file.
    pub fn keeps_stored(&self) -> bool {
        !self.default_entries.is_empty()
    }

    /// `keepStored`: put back into a stripped settings file the values `stored`, the file before
    /// this write, held at or under paths the policy defaults: equal to the policy's default, they
    /// are still the user's choice. A key `is_atomic` names comes back whole or not at all.
    pub fn keep_stored(
        &self,
        stripped: &Value,
        settings: &Value,
        stored: &Value,
        is_atomic: &dyn Fn(&str) -> bool,
    ) -> Result<Value, String> {
        if !self.keeps_stored() {
            return Ok(stripped.clone());
        }
        let encoded = encode(settings)?;
        let restoring = Restoring {
            settings,
            encoded: &encoded,
            stored,
            is_atomic,
        };
        // A default inside an atomic setting restores that whole setting, never part of it.
        Ok(self
            .restored_paths(is_atomic)
            .iter()
            .fold(stripped.clone(), |tree, path| restoring.restore(tree, path)))
    }

    /// The paths `keep_stored` puts back: each default, cut at an atomic setting, and the legacy
    /// key a defaulted setting replaced, which an older file holds the user's choice in.
    fn restored_paths(&self, is_atomic: &dyn Fn(&str) -> bool) -> Vec<Segments> {
        let defaults = self.default_entries.iter().map(|entry| {
            let atomic_at = entry.segments.iter().position(|segment| is_atomic(segment));
            match atomic_at {
                Some(index) => entry.segments[..=index].to_vec(),
                None => entry.segments.clone(),
            }
        });
        let legacy = DERIVED_FROM
            .iter()
            .filter(|(_, source)| {
                self.default_entries
                    .iter()
                    .any(|entry| entry.path == *source)
            })
            .map(|(legacy, _)| vec![(*legacy).to_string()]);
        defaults.chain(legacy).collect()
    }
}

struct Restoring<'a> {
    settings: &'a Value,
    encoded: &'a Value,
    stored: &'a Value,
    is_atomic: &'a dyn Fn(&str) -> bool,
}

impl Restoring<'_> {
    fn restore(&self, tree: Value, segments: &[String]) -> Value {
        let Some(previous) = get_path(self.stored, segments) else {
            return tree;
        };
        let atomic = (self.is_atomic)(segments.last().map_or("", String::as_str));
        if let (Value::Object(previous), false) = (previous, atomic) {
            return previous.keys().fold(tree, |tree, key| {
                let mut inner = segments.to_vec();
                inner.push(key.clone());
                self.restore(tree, &inner)
            });
        }
        let unchanged =
            get_path(self.encoded, segments).is_some_and(|value| json_equal(previous, value));
        if get_path(&tree, segments).is_none() && unchanged {
            set_path(&tree, segments, get_path(self.settings, segments))
        } else {
            tree
        }
    }
}

/// A `ForwardCompatible` field is a transformation in the TypeScript schema, so its own fields
/// are not listed there.
fn listed_schema(field: &Field) -> Option<&Schema> {
    (!matches!(field.presence, Presence::ForwardCompatible)).then_some(&field.schema)
}

fn leaves(
    path: &str,
    value: Option<&Value>,
    schema: Option<&Schema>,
    out: &mut Vec<(String, Option<Value>)>,
) {
    let fields = schema.map_or(&[][..], Schema::fields);
    let children = value.and_then(Value::as_object);
    let mut keys: Vec<&str> = fields.iter().map(|field| field.name).collect();
    for key in children.into_iter().flat_map(Map::keys) {
        if !keys.contains(&key.as_str()) {
            keys.push(key);
        }
    }
    if keys.is_empty() {
        out.push((path.to_string(), value.cloned()));
    }
    for key in keys {
        let field = fields.iter().find(|field| field.name == key);
        leaves(
            &format!("{path}.{key}"),
            children.and_then(|children| children.get(key)),
            field.and_then(listed_schema),
            out,
        );
    }
}

/// `listManageableSettings`: every path a policy can manage, with its built-in default. Fields
/// come from the schema, since optional ones have no default to find; keys from the default cover
/// records.
pub fn list_manageable_settings() -> Result<Vec<(String, Option<Value>)>, String> {
    let built_in = encode(default_server_settings())?;
    let mut listed = Vec::new();
    for field in server_settings_fields() {
        let derived = DERIVED_FROM.iter().any(|(legacy, _)| *legacy == field.name);
        if !derived && !UNMANAGEABLE_KEYS.contains(&field.name) {
            let value = built_in.get(field.name);
            leaves(field.name, value, listed_schema(field), &mut listed);
        }
    }
    listed.sort_by(|(left, _), (right, _)| locale_compare(left, right));
    Ok(listed)
}

/// `overridden` names a group of settings by the start of their path.
fn unheld_override(lock: &Entry, locks: &[Entry]) -> Option<&'static str> {
    OVERRIDDEN_BY
        .iter()
        .find(|(overridden, by)| {
            let touches = lock.path.starts_with(overridden)
                || overridden.starts_with(&format!("{}.", lock.path));
            touches && !locks.iter().any(|other| other.path == *by)
        })
        .map(|(_, by)| *by)
}

/// `makeManagedSettings`: build the overlay for a policy's settings, or describe the first entry
/// this build cannot apply. `settings` holds a `ManagedPolicySetting` per path.
pub fn make_managed_settings(
    settings: &Map<String, Value>,
    max_runtime_mode: Option<RuntimeMode>,
) -> Result<ManagedSettings, String> {
    let mut defaults: Vec<Entry> = Vec::new();
    let mut locks: Vec<Entry> = Vec::new();
    for (path, setting) in settings {
        let segments: Segments = path.split('.').map(str::to_string).collect();
        if segments.iter().any(String::is_empty) {
            return Err(format!("\"{path}\" is not a settings path"));
        }
        let head = segments[0].as_str();
        let known = server_settings_fields()
            .iter()
            .any(|field| field.name == head);
        if !known || UNMANAGEABLE_KEYS.contains(&head) {
            return Err(format!(
                "\"{path}\" is not a setting this version can manage"
            ));
        }
        if let Some((_, source)) = DERIVED_FROM.iter().find(|(legacy, _)| *legacy == head) {
            return Err(format!(
                "\"{head}\" follows \"{source}\"; manage \"{source}\" instead"
            ));
        }
        let entry = Entry {
            path: path.clone(),
            segments,
            value: setting["value"].clone(),
        };
        if setting["locked"] == true {
            locks.push(entry);
        } else {
            defaults.push(entry);
        }
    }

    for lock in &locks {
        if let Some(by) = unheld_override(lock, &locks) {
            return Err(format!(
                "\"{}\" can be overridden by \"{by}\"; lock \"{by}\" too",
                lock.path
            ));
        }
        // An instance's fields override each other: a variable replaces launch arguments, a home
        // path rewrites a home variable, and a setup mode brings its own runtime.
        if let [head, instance_id, _, ..] = lock.segments.as_slice()
            && head == "providerInstances"
        {
            return Err(format!(
                "\"{}\" is one field of a provider instance whose fields override each other; lock \"providerInstances.{instance_id}\" as a whole, or pin fields with limits.providers.instances",
                lock.path
            ));
        }
    }

    // Apply every entry to the built-in defaults at once, and read each value back: a typo in a
    // nested key or a value of the wrong type does not survive the round trip.
    let built_in = encode(default_server_settings())?;
    let all: Vec<&Entry> = defaults.iter().chain(&locks).collect();
    // A user's stored null would leave a nested lock building a partial object, so lock the whole
    // setting instead.
    let inside_nullable = all.iter().find(|entry| {
        (1..entry.segments.len()).any(|length| {
            let emptied = set_path(&built_in, &entry.segments[..length], Some(&Value::Null));
            decode_server_settings(&emptied).is_some()
        })
    });
    if let Some(entry) = inside_nullable {
        return Err(format!(
            "\"{}\" is inside a setting that can be empty; manage \"{}\" as a whole",
            entry.path, entry.segments[0]
        ));
    }
    let applied = all.iter().fold(built_in.clone(), |tree, entry| {
        set_path(&tree, &entry.segments, Some(&entry.value))
    });
    let Some(decoded) = decode_server_settings(&applied) else {
        return Err("a managed setting has a value of the wrong type".to_string());
    };
    let round_trip = encode(&decoded)?;
    let lost = all.iter().find(|entry| {
        !get_path(&round_trip, &entry.segments).is_some_and(|value| json_equal(value, &entry.value))
    });
    if let Some(entry) = lost {
        return Err(format!(
            "\"{}\" is not a setting this version can manage, or its value is invalid",
            entry.path
        ));
    }
    // The server moves a credential it finds in settings into the user's secret store, where a
    // policy's would outlive the policy. Built-in defaults hold none, so any found is the
    // policy's.
    let mut holds_credential = false;
    map_settings_secrets(&decoded, |secret| {
        holds_credential |= secret.sensitive && !secret.redacted && !secret.value.is_empty();
        SecretValue {
            value: secret.value.clone(),
            redacted: secret.redacted,
        }
    });
    if holds_credential {
        return Err("a managed setting holds a credential, which every user can read in the policy; deploy credentials another way".to_string());
    }
    // Defaults fill in what the file leaves out, so an entry a default adds to a record such as
    // `providerInstances` would come back each time the user removed it.
    let adds_entry = defaults.iter().find(|entry| {
        get_path(&built_in, &entry.segments).map_or(entry.segments.len() > 1, |existing| {
            adds_keys(existing, &entry.value)
        })
    });
    if let Some(entry) = adds_entry {
        return Err(format!(
            "\"{}\" adds entries users could not remove; lock it instead",
            entry.path
        ));
    }
    // A managed default above the ceiling would start every thread in a mode the policy refuses.
    let mode = decoded["defaultRuntimeMode"].as_str().unwrap_or_default();
    if all.iter().any(|entry| entry.path == "defaultRuntimeMode")
        && max_runtime_mode.is_some_and(|ceiling| is_runtime_mode_above(mode, ceiling))
    {
        return Err("\"defaultRuntimeMode\" is above \"limits.maxRuntimeMode\"".to_string());
    }

    let with_entries = |tree: Value| {
        defaults.iter().fold(tree, |tree, entry| {
            set_path(&tree, &entry.segments, Some(&entry.value))
        })
    };
    let defaults_tree = with_entries(Value::Object(Map::new()));
    let effective_defaults = sync_idle_compaction(decode(&with_entries(built_in.clone()))?);
    let locks: Vec<Lock> = locks
        .into_iter()
        .map(|entry| Lock {
            decoded_value: get_path(&decoded, &entry.segments)
                .cloned()
                .unwrap_or_default(),
            path: entry.path,
            segments: entry.segments,
            value: entry.value,
        })
        .collect();
    Ok(ManagedSettings {
        defaults: effective_defaults,
        locked_paths: locks.iter().map(|lock| lock.path.clone()).collect(),
        default_entries: defaults,
        defaults_tree,
        locks,
        max_runtime_mode,
    })
}

#[cfg(test)]
#[path = "make_managed_settings_tests.rs"]
mod make_managed_settings_tests;
