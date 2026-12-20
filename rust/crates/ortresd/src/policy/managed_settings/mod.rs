#![allow(dead_code, clippy::type_complexity)]

//! Port of `apps/server/src/policy/managedSettings.ts` part 1 (shared types and helpers).
//!
//! `ServerSettings` has no generated Rust type yet and the full settings schema
//! encode/decode is not exposed in Rust, so settings objects are handled as
//! `serde_json::Value` here. The functions blocked on the missing schema are listed in the
//! issue report.

use std::sync::Arc;

use serde_json::{Map, Value};

/// `PROJECT_OVERRIDE_KEYS`: `Object.keys(ProjectSettingsOverrides.fields)`, in contract order.
pub const PROJECT_OVERRIDE_KEYS: [&str; 28] = [
    "worktreeCleanup",
    "defaultModelSelection",
    "defaultRuntimeMode",
    "defaultThreadEnvMode",
    "newWorktreesStartFromOrigin",
    "worktreeSubmodules",
    "defaultAutoPull",
    "defaultProjectScripts",
    "enableAgentBrowserAccess",
    "enableAgentDeviceAccess",
    "textGenerationModelSelection",
    "threadTitleInstructions",
    "sourceControlWriterModelSelection",
    "reviewGuideModelSelection",
    "reviewGuideInstructions",
    "sourceControlWritingStyle",
    "removeAgentCreditsOnMerge",
    "branchNamingMode",
    "branchNamePrefix",
    "branchNameInstructions",
    "pullRequestMergeMethod",
    "sidebarAutoSettleOnMerge",
    "sidebarAutoSettleAfterDays",
    "sidebarAutoSettleKeepPullRequests",
    "continueThreadsAfterServerUpdate",
    "responseStreamingMode",
    "speechProjectCustomWords",
    "providerInstances",
];

/// `UNMANAGEABLE_KEYS`.
pub const UNMANAGEABLE_KEYS: [&str; 4] = [
    "projectSettingsOverrides",
    "projectAgentBrowserAccessOverrides",
    "projectAutoPullOverrides",
    "projectScriptOverrides",
];

/// `DERIVED_FROM`.
pub const DERIVED_FROM: [(&str, &str); 1] = [("compactIdleThreads", "idleCompaction")];

/// `OVERRIDDEN_BY`.
pub const OVERRIDDEN_BY: [(&str, &str); 1] = [("storageCleanup.worktree", "worktreeCleanup")];

/// `Segments`.
pub type Segments = Vec<String>;

/// `RuntimeMode` from `packages/contracts/src/providerPolicy.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeMode {
    ApprovalRequired,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

impl RuntimeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ApprovalRequired => "approval-required",
            Self::AutoAcceptEdits => "auto-accept-edits",
            Self::Auto => "auto",
            Self::FullAccess => "full-access",
        }
    }

    fn rank(self) -> u32 {
        match self {
            Self::ApprovalRequired => 0,
            Self::AutoAcceptEdits => 1,
            Self::Auto => 2,
            Self::FullAccess => 3,
        }
    }
}

fn runtime_mode_rank(mode: &str) -> Option<u32> {
    match mode {
        "approval-required" => Some(0),
        "auto-accept-edits" => Some(1),
        "auto" => Some(2),
        "full-access" => Some(3),
        _ => None,
    }
}

/// `isRuntimeModeAbove` for a serialized runtime mode string.
fn is_runtime_mode_above(mode: &str, ceiling: RuntimeMode) -> bool {
    runtime_mode_rank(mode).is_some_and(|rank| rank > ceiling.rank())
}

/// `syncIdleCompaction`: values the policy sets carry the legacy boolean switch.
pub fn sync_idle_compaction(settings: Value) -> Value {
    let Value::Object(mut record) = settings else {
        return settings;
    };
    let Some(idle) = record.get("idleCompaction").cloned() else {
        return Value::Object(record);
    };
    let compact = Value::Bool(idle.as_str() == Some("beforeCacheExpires"));
    record.insert("idleCompaction".to_string(), idle);
    record.insert("compactIdleThreads".to_string(), compact);
    Value::Object(record)
}

/// `isRecord`.
pub fn is_record(value: &Value) -> bool {
    matches!(value, Value::Object(_))
}

/// `getPath`.
pub fn get_path<'a>(tree: &'a Value, segments: &[String]) -> Option<&'a Value> {
    let mut current = tree;
    for segment in segments {
        let Value::Object(record) = current else {
            return None;
        };
        current = record.get(segment)?;
    }
    Some(current)
}

/// `setPath`; `None` stands for `undefined` and deletes the key at the end of the path.
pub fn set_path(tree: &Value, segments: &[String], value: Option<&Value>) -> Value {
    let Some((head, rest)) = segments.split_first() else {
        return value.cloned().unwrap_or(Value::Null);
    };
    let mut record = match tree {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    if value.is_none() && rest.is_empty() {
        record.shift_remove(head);
        return Value::Object(record);
    }
    let child = record.get(head).cloned().unwrap_or(Value::Null);
    let next = set_path(&child, rest, value);
    record.insert(head.clone(), next);
    Value::Object(record)
}

/// `fillMissing`.
pub fn fill_missing(target: &Value, defaults: &Value) -> Value {
    let (Value::Object(target_record), Value::Object(defaults_record)) = (target, defaults) else {
        return target.clone();
    };
    let mut next = target_record.clone();
    for (key, value) in defaults_record {
        let filled = match target_record.get(key) {
            Some(existing) => fill_missing(existing, value),
            None => value.clone(),
        };
        next.insert(key.clone(), filled);
    }
    Value::Object(next)
}

/// `jsonEqual`.
pub fn json_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(left), Value::Bool(right)) => left == right,
        (Value::String(left), Value::String(right)) => left == right,
        (Value::Number(left), Value::Number(right)) => left
            .as_f64()
            .is_some_and(|left| Some(left) == right.as_f64()),
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(item, other)| json_equal(item, other))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, value)| {
                    right.get(key).is_some_and(|other| json_equal(value, other))
                })
        }
        _ => false,
    }
}

/// `matchesLock`.
pub fn matches_lock(value: &Value, lock: &Value) -> bool {
    match (value, lock) {
        (Value::Object(value_record), Value::Object(lock_record)) => {
            value_record
                .iter()
                .all(|(key, child)| match lock_record.get(key) {
                    Some(lock_child) => matches_lock(child, lock_child),
                    None => false,
                })
        }
        _ => json_equal(value, lock),
    }
}

/// `addsKeys`.
pub fn adds_keys(existing: &Value, value: &Value) -> bool {
    let (Value::Object(existing_record), Value::Object(value_record)) = (existing, value) else {
        return false;
    };
    value_record
        .iter()
        .any(|(key, child)| match existing_record.get(key) {
            Some(existing_child) => adds_keys(existing_child, child),
            None => true,
        })
}

/// `ManagedSettings` (over `serde_json::Value`, see the module note).
pub struct ManagedSettings {
    pub with_defaults: Arc<dyn Fn(&Value) -> Value + Send + Sync>,
    pub defaults: Value,
    pub apply_locks: Arc<dyn Fn(&Value) -> Value + Send + Sync>,
    pub vet_write: Arc<dyn Fn(&Value, &Value, &Value) -> Value + Send + Sync>,
    pub locked_paths: Vec<String>,
    pub keep_stored:
        Option<Arc<dyn Fn(&Value, &Value, &Value, &dyn Fn(&str) -> bool) -> Value + Send + Sync>>,
}

/// `Entry`.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub path: String,
    pub segments: Segments,
    pub value: Value,
}

/// `Lock`.
#[derive(Debug, Clone, PartialEq)]
pub struct Lock {
    pub path: String,
    pub segments: Segments,
    pub value: Value,
    pub decoded_value: Value,
}

/// `lockTargets`: locked paths as stored in the top level and in each project's overrides.
pub fn lock_targets(encoded: &Value, entry: &Entry) -> Vec<Segments> {
    let Some(head) = entry.segments.first() else {
        return vec![entry.segments.clone()];
    };
    if !PROJECT_OVERRIDE_KEYS.contains(&head.as_str()) {
        return vec![entry.segments.clone()];
    }
    let projects = get_path(encoded, &["projectSettingsOverrides".to_string()]);
    let project_targets: Vec<Segments> = match projects {
        Some(Value::Object(projects)) => projects
            .iter()
            .filter(|(_, overrides)| {
                matches!(overrides, Value::Object(record) if record.get(head).is_some())
            })
            .map(|(project_id, _)| {
                let mut segments = vec!["projectSettingsOverrides".to_string(), project_id.clone()];
                segments.extend(entry.segments.clone());
                segments
            })
            .collect(),
        _ => Vec::new(),
    };
    let mut targets = vec![entry.segments.clone()];
    targets.extend(project_targets);
    targets
}

/// `clampDefaultRuntimeModes`.
pub fn clamp_default_runtime_modes(settings: Value, ceiling: RuntimeMode) -> Value {
    let Some(map) = settings.as_object() else {
        return settings;
    };
    let default_above = map
        .get("defaultRuntimeMode")
        .and_then(Value::as_str)
        .is_some_and(|mode| is_runtime_mode_above(mode, ceiling));
    let projects_above: Vec<String> = match map.get("projectSettingsOverrides") {
        Some(Value::Object(projects)) => projects
            .iter()
            .filter_map(|(project_id, overrides)| {
                let mode = overrides.as_object()?.get("defaultRuntimeMode")?.as_str()?;
                is_runtime_mode_above(mode, ceiling).then(|| project_id.clone())
            })
            .collect(),
        _ => Vec::new(),
    };
    if !default_above && projects_above.is_empty() {
        return settings;
    }
    let mut next = map.clone();
    if default_above {
        next.insert(
            "defaultRuntimeMode".to_string(),
            Value::String(ceiling.as_str().to_string()),
        );
    }
    if let Some(Value::Object(mut projects)) = next.get("projectSettingsOverrides").cloned() {
        for project_id in &projects_above {
            if let Some(Value::Object(mut overrides)) = projects.get(project_id).cloned() {
                overrides.insert(
                    "defaultRuntimeMode".to_string(),
                    Value::String(ceiling.as_str().to_string()),
                );
                projects.insert(project_id.clone(), Value::Object(overrides));
            }
        }
        next.insert(
            "projectSettingsOverrides".to_string(),
            Value::Object(projects),
        );
    }
    Value::Object(next)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn segments(parts: &[&str]) -> Segments {
        parts.iter().map(|part| (*part).to_string()).collect()
    }

    fn entry(path: &str, value: Value) -> Entry {
        Entry {
            path: path.to_string(),
            segments: path.split('.').map(str::to_string).collect(),
            value,
        }
    }

    #[test]
    fn constants_match_the_contract_lists() {
        assert_eq!(PROJECT_OVERRIDE_KEYS.len(), 28);
        assert!(PROJECT_OVERRIDE_KEYS.contains(&"worktreeCleanup"));
        assert!(PROJECT_OVERRIDE_KEYS.contains(&"defaultRuntimeMode"));
        assert!(PROJECT_OVERRIDE_KEYS.contains(&"providerInstances"));
        assert_eq!(
            UNMANAGEABLE_KEYS,
            [
                "projectSettingsOverrides",
                "projectAgentBrowserAccessOverrides",
                "projectAutoPullOverrides",
                "projectScriptOverrides",
            ]
        );
        assert_eq!(DERIVED_FROM, [("compactIdleThreads", "idleCompaction")]);
        assert_eq!(
            OVERRIDDEN_BY,
            [("storageCleanup.worktree", "worktreeCleanup")]
        );
    }

    #[test]
    fn is_record_accepts_only_objects() {
        assert!(is_record(&json!({})));
        assert!(is_record(&json!({"a": 1})));
        assert!(!is_record(&json!(null)));
        assert!(!is_record(&json!([])));
        assert!(!is_record(&json!("text")));
        assert!(!is_record(&json!(1)));
    }

    #[test]
    fn get_path_walks_objects_and_stops_at_non_records() {
        let tree = json!({
            "storageCleanup": {"worktree": {"enabled": true}},
            "list": [1, 2],
        });
        assert_eq!(
            get_path(&tree, &segments(&["storageCleanup", "worktree", "enabled"])),
            Some(&json!(true))
        );
        assert_eq!(
            get_path(&tree, &segments(&["storageCleanup", "missing"])),
            None
        );
        assert_eq!(get_path(&tree, &segments(&["list", "0"])), None);
        assert_eq!(get_path(&tree, &[]), Some(&tree));
    }

    #[test]
    fn set_path_creates_objects_overwrites_and_deletes() {
        let empty = json!({});
        assert_eq!(
            set_path(
                &empty,
                &segments(&["storageCleanup", "worktree"]),
                Some(&json!(true))
            ),
            json!({"storageCleanup": {"worktree": true}})
        );
        let existing = json!({"other": 1, "a": {"b": 2, "c": 3}});
        assert_eq!(
            set_path(&existing, &segments(&["a", "b"]), Some(&json!(9))),
            json!({"other": 1, "a": {"b": 9, "c": 3}})
        );
        assert_eq!(
            set_path(&existing, &segments(&["a", "b"]), None),
            json!({"other": 1, "a": {"c": 3}})
        );
        assert_eq!(
            set_path(&json!(5), &segments(&["a"]), Some(&json!(1))),
            json!({"a": 1})
        );
        assert_eq!(set_path(&empty, &[], Some(&json!("value"))), json!("value"));
    }

    #[test]
    fn fill_missing_fills_defaults_and_recurses_only_through_objects() {
        assert_eq!(
            fill_missing(
                &json!({"a": 1, "nested": {"keep": true}}),
                &json!({
                    "a": 2,
                    "b": "default",
                    "nested": {"keep": false, "add": [1]},
                    "plain": {"x": 1},
                })
            ),
            json!({
                "a": 1,
                "nested": {"keep": true, "add": [1]},
                "b": "default",
                "plain": {"x": 1},
            })
        );
        assert_eq!(fill_missing(&json!(null), &json!({"a": 1})), json!(null));
        assert_eq!(
            fill_missing(&json!({"a": 1}), &json!(null)),
            json!({"a": 1})
        );
        assert_eq!(
            fill_missing(&json!({"a": {"x": 1}}), &json!({"a": "text"})),
            json!({"a": {"x": 1}})
        );
    }

    #[test]
    fn json_equal_compares_primitives_arrays_and_objects() {
        assert!(json_equal(&json!(null), &json!(null)));
        assert!(json_equal(&json!(1), &json!(1)));
        assert!(!json_equal(&json!(1), &json!("1")));
        assert!(!json_equal(&json!(true), &json!(1)));
        assert!(json_equal(&json!([1, {"a": 2}]), &json!([1, {"a": 2}])));
        assert!(!json_equal(&json!([1, 2]), &json!([2, 1])));
        assert!(!json_equal(&json!([1]), &json!([1, 2])));
        assert!(json_equal(
            &json!({"a": 1, "b": 2}),
            &json!({"b": 2, "a": 1})
        ));
        assert!(!json_equal(&json!({"a": 1}), &json!({"a": 1, "b": 2})));
        assert!(!json_equal(&json!({}), &json!([])));
    }

    #[test]
    fn matches_lock_matches_partial_objects_and_compares_primitives() {
        let lock = json!({"enabled": true, "config": {"a": 1, "b": [1, 2]}});
        assert!(matches_lock(&json!({"config": {"b": [1, 2]}}), &lock));
        assert!(matches_lock(&json!({"enabled": true}), &lock));
        assert!(!matches_lock(&json!({"enabled": false}), &lock));
        assert!(!matches_lock(&json!({"extra": true}), &lock));
        assert!(!matches_lock(&json!({"config": {"b": [2, 1]}}), &lock));
        assert!(matches_lock(&json!("locked"), &json!("locked")));
        assert!(!matches_lock(&json!("locked"), &json!("other")));
        assert!(matches_lock(&json!({}), &json!({"enabled": true})));
        assert!(matches_lock(
            &json!({"enabled": true}),
            &json!({"enabled": true})
        ));
    }

    #[test]
    fn adds_keys_detects_new_keys_at_any_depth() {
        let existing = json!({"a": {"b": 1}, "c": true});
        assert!(!adds_keys(&existing, &json!({"a": {"b": 2}, "c": false})));
        assert!(!adds_keys(&existing, &json!({})));
        assert!(adds_keys(&existing, &json!({"new": 1})));
        assert!(adds_keys(&existing, &json!({"a": {"new": 1}})));
        assert!(!adds_keys(&json!(null), &json!({"a": 1})));
        assert!(!adds_keys(&existing, &json!([])));
    }

    #[test]
    fn lock_targets_adds_project_overrides_for_project_keys() {
        let encoded = json!({
            "projectSettingsOverrides": {
                "project-1": {"worktreeCleanup": {"enabled": true}},
                "project-2": {"defaultRuntimeMode": "auto"},
                "project-3": "not a record",
                "project-4": {"worktreeCleanup": null},
            },
        });
        assert_eq!(
            lock_targets(&encoded, &entry("storageCleanup.worktree", json!(true))),
            vec![segments(&["storageCleanup", "worktree"])]
        );
        assert_eq!(
            lock_targets(&encoded, &entry("worktreeCleanup", json!(true))),
            vec![
                segments(&["worktreeCleanup"]),
                segments(&["projectSettingsOverrides", "project-1", "worktreeCleanup"]),
                segments(&["projectSettingsOverrides", "project-4", "worktreeCleanup"]),
            ]
        );
        assert_eq!(
            lock_targets(&json!({}), &entry("defaultRuntimeMode", json!("auto"))),
            vec![segments(&["defaultRuntimeMode"])]
        );
    }

    #[test]
    fn sync_idle_compaction_sets_the_legacy_switch() {
        assert_eq!(
            sync_idle_compaction(json!({"other": 1})),
            json!({"other": 1})
        );
        assert_eq!(
            sync_idle_compaction(json!({"idleCompaction": "beforeCacheExpires"})),
            json!({
                "idleCompaction": "beforeCacheExpires",
                "compactIdleThreads": true,
            })
        );
        assert_eq!(
            sync_idle_compaction(json!({"idleCompaction": "off", "compactIdleThreads": true})),
            json!({
                "idleCompaction": "off",
                "compactIdleThreads": false,
            })
        );
        assert_eq!(sync_idle_compaction(json!(null)), json!(null));
    }

    #[test]
    fn clamp_default_runtime_modes_clamps_global_and_project_modes() {
        let settings = json!({
            "defaultRuntimeMode": "full-access",
            "projectSettingsOverrides": {
                "p1": {"defaultRuntimeMode": "full-access"},
                "p2": {"defaultRuntimeMode": "auto"},
                "p3": {"other": true},
            },
        });
        assert_eq!(
            clamp_default_runtime_modes(settings.clone(), RuntimeMode::FullAccess),
            settings
        );
        assert_eq!(
            clamp_default_runtime_modes(settings.clone(), RuntimeMode::Auto),
            json!({
                "defaultRuntimeMode": "auto",
                "projectSettingsOverrides": {
                    "p1": {"defaultRuntimeMode": "auto"},
                    "p2": {"defaultRuntimeMode": "auto"},
                    "p3": {"other": true},
                },
            })
        );
        assert_eq!(
            clamp_default_runtime_modes(settings.clone(), RuntimeMode::AutoAcceptEdits),
            json!({
                "defaultRuntimeMode": "auto-accept-edits",
                "projectSettingsOverrides": {
                    "p1": {"defaultRuntimeMode": "auto-accept-edits"},
                    "p2": {"defaultRuntimeMode": "auto-accept-edits"},
                    "p3": {"other": true},
                },
            })
        );
        let below = json!({
            "defaultRuntimeMode": "approval-required",
            "projectSettingsOverrides": {"p1": {"defaultRuntimeMode": "auto"}},
        });
        assert_eq!(
            clamp_default_runtime_modes(below.clone(), RuntimeMode::Auto),
            below
        );
        assert_eq!(
            clamp_default_runtime_modes(
                json!({"defaultRuntimeMode": "unknown"}),
                RuntimeMode::ApprovalRequired
            ),
            json!({"defaultRuntimeMode": "unknown"})
        );
        assert_eq!(
            clamp_default_runtime_modes(
                json!({"projectSettingsOverrides": {"p1": {"defaultRuntimeMode": "full-access"}}}),
                RuntimeMode::Auto
            ),
            json!({
                "projectSettingsOverrides": {"p1": {"defaultRuntimeMode": "auto"}},
            })
        );
    }

    #[test]
    fn runtime_mode_above_ranks_the_contract_literals() {
        assert!(is_runtime_mode_above("full-access", RuntimeMode::Auto));
        assert!(!is_runtime_mode_above("auto", RuntimeMode::Auto));
        assert!(is_runtime_mode_above(
            "auto-accept-edits",
            RuntimeMode::ApprovalRequired
        ));
        assert!(!is_runtime_mode_above(
            "unknown",
            RuntimeMode::ApprovalRequired
        ));
        assert_eq!(
            [
                RuntimeMode::ApprovalRequired,
                RuntimeMode::AutoAcceptEdits,
                RuntimeMode::Auto,
                RuntimeMode::FullAccess,
            ]
            .map(RuntimeMode::as_str),
            [
                "approval-required",
                "auto-accept-edits",
                "auto",
                "full-access"
            ]
        );
    }
}
