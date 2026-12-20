#![allow(dead_code)]

//! Port of `apps/server/src/provider/ProjectSettingsOverrideSweep.ts`.
//!
//! `deleted_project_override_patch` is ported. `sweep` is NOT DONE: it needs
//! `Settings.ServerSettingsService` (`getSettings`/`updateSettings`, #1134 still open) and
//! `ProjectStore.ProjectStoreV2.list({ includeDeleted: true })`, neither of which is ported in
//! this Rust tree.

use serde_json::{Map, Value};

/// `deletedProjectOverridePatch`.
pub fn deleted_project_override_patch(entry: Option<&Value>) -> Option<Value> {
    let worktree_cleanup = entry?.as_object()?.get("worktreeCleanup")?;
    // Keep cleanup policy for deleted threads; omitting providerInstances would preserve obsolete references in the merge.
    let mut patch = Map::new();
    patch.insert("worktreeCleanup".to_owned(), worktree_cleanup.clone());
    patch.insert("providerInstances".to_owned(), Value::Object(Map::new()));
    Some(Value::Object(patch))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn returns_none_for_an_undefined_or_cleanup_less_entry() {
        assert_eq!(deleted_project_override_patch(None), None);
        let without_cleanup = json!({
            "providerInstances": {"codex": {"enabled": false}},
        });
        assert_eq!(deleted_project_override_patch(Some(&without_cleanup)), None);
    }

    #[test]
    fn keeps_worktree_cleanup_and_clears_provider_instances() {
        let with_cleanup = json!({
            "worktreeCleanup": {"mode": "custom", "rules": {"worktreeAfterDays": 8}},
            "providerInstances": {"codex": {"enabled": false}},
            "defaultRuntimeMode": "full-access",
        });
        assert_eq!(
            deleted_project_override_patch(Some(&with_cleanup)),
            Some(json!({
                "worktreeCleanup": {"mode": "custom", "rules": {"worktreeAfterDays": 8}},
                "providerInstances": {},
            }))
        );
    }

    #[test]
    fn a_null_cleanup_is_still_defined_and_is_kept() {
        let with_null = json!({"worktreeCleanup": null});
        assert_eq!(
            deleted_project_override_patch(Some(&with_null)),
            Some(json!({"worktreeCleanup": null, "providerInstances": {}}))
        );
    }
}
