#![allow(dead_code)]
//! Partial port of `packages/shared/src/projectSettings.ts`.
//!
//! NOT PORTED (need a typed `ServerSettings`, which Rust does not have yet; `ortresd` works on
//! `serde_json::Value`): `ResolvedProjectSettings`, `EMPTY_OVERRIDES`, `ENVIRONMENT_SOURCES`,
//! `LegacyProjectSettingsFields`, `resolveProjectSettings` (all overloads), `applyProjectFile`,
//! `resolveProjectFileBackedSetting`, `resolveProjectOverrides`, `resolveWorktreeCleanup`
//! (needs `WorktreeCleanupRules`, not in Rust yet). `readCustomModelEntries` lives in
//! `ortres-provider`, which depends on this crate, so it cannot be called from here.

use serde_json::{Map, Value};

use ortres_paths::normalize_project_path_for_comparison;

/// `ProjectSettingSource`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectSettingSource {
    Environment,
    Project,
    TJson,
}

impl ProjectSettingSource {
    /// The TS string value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Environment => "environment",
            Self::Project => "project",
            Self::TJson => "t3.json",
        }
    }
}

/// `ThreadEnvMode`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadEnvMode {
    Local,
    Worktree,
}

/// `hasProjectSettingsOverrides`, over the `projectSettingsOverrides` record.
/// JSON has no `undefined`, so a key present in an entry is an override; an empty entry is not.
pub fn has_project_settings_overrides(overrides: &Map<String, Value>) -> bool {
    overrides
        .values()
        .any(|entry| entry.as_object().is_some_and(|object| !object.is_empty()))
}

/// `clearProjectSettingsOverrides`, for one project's entry (`None` when the project has none).
/// Returns the entry left after removing `keys`, or `None` when nothing remains.
pub fn clear_project_settings_overrides(
    current: Option<&Map<String, Value>>,
    keys: &[&str],
) -> Option<Map<String, Value>> {
    let mut next = current?.clone();
    for key in keys {
        next.remove(*key);
    }
    (!next.is_empty()).then_some(next)
}

/// `resolveSendEnvMode`
pub fn resolve_send_env_mode(
    requested_env_mode: ThreadEnvMode,
    is_git_repo: bool,
    tracks_git_repositories: bool,
) -> ThreadEnvMode {
    if is_git_repo || tracks_git_repositories {
        requested_env_mode
    } else {
        ThreadEnvMode::Local
    }
}

/// `resolveNewThreadEnvMode`. `configured_from_environment` is
/// `projectSettings.sources.defaultThreadEnvMode === "environment"`.
pub fn resolve_new_thread_env_mode(
    configured: ThreadEnvMode,
    configured_from_environment: bool,
    workspace_root: Option<&str>,
    new_projects_root: Option<&str>,
    project_has_threads: bool,
) -> ThreadEnvMode {
    let (Some(workspace_root), Some(new_projects_root)) = (workspace_root, new_projects_root)
    else {
        return configured;
    };
    if configured == ThreadEnvMode::Local || project_has_threads || !configured_from_environment {
        return configured;
    }
    let root = normalize_project_path_for_comparison(new_projects_root);
    let folder = normalize_project_path_for_comparison(workspace_root);
    let separator = if root.contains('\\') { "\\" } else { "/" };
    let prefix = if root.ends_with(separator) {
        root
    } else {
        format!("{root}{separator}")
    };
    let is_new_project_folder = folder.starts_with(&prefix)
        && folder.len() > prefix.len()
        && !folder[prefix.len()..].contains(separator);
    if is_new_project_folder {
        ThreadEnvMode::Local
    } else {
        configured
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn uses_local_for_non_git_projects_requesting_either_mode() {
        for mode in [ThreadEnvMode::Local, ThreadEnvMode::Worktree] {
            assert_eq!(
                resolve_send_env_mode(mode, false, false),
                ThreadEnvMode::Local
            );
        }
    }

    #[test]
    fn preserves_the_requested_mode_for_git_repositories() {
        for mode in [ThreadEnvMode::Local, ThreadEnvMode::Worktree] {
            assert_eq!(resolve_send_env_mode(mode, true, false), mode);
            assert_eq!(resolve_send_env_mode(mode, false, true), mode);
        }
    }

    // TS: "ignores an override left undefined by a forward-compatible decode". JSON cannot hold
    // `undefined`, so the equivalent input is an entry with no keys.
    #[test]
    fn an_empty_entry_is_not_an_override() {
        let mut overrides = Map::new();
        overrides.insert("project-a".to_string(), json!({}));
        assert!(!has_project_settings_overrides(&overrides));
        overrides.insert(
            "project-b".to_string(),
            json!({ "defaultRuntimeMode": null }),
        );
        assert!(has_project_settings_overrides(&overrides));
    }

    #[test]
    fn clear_removes_the_keys_and_drops_an_empty_entry() {
        let entry = json!({ "worktreeCleanup": { "mode": "off" }, "defaultAutoPull": false });
        let entry = entry.as_object().unwrap();
        let kept = clear_project_settings_overrides(Some(entry), &["worktreeCleanup"]).unwrap();
        assert_eq!(kept.get("defaultAutoPull"), Some(&json!(false)));
        assert_eq!(kept.len(), 1);
        assert_eq!(
            clear_project_settings_overrides(Some(entry), &["worktreeCleanup", "defaultAutoPull"]),
            None
        );
        assert_eq!(
            clear_project_settings_overrides(None, &["worktreeCleanup"]),
            None
        );
    }

    #[test]
    fn a_new_projects_first_thread_starts_in_its_checkout() {
        assert_eq!(
            resolve_new_thread_env_mode(
                ThreadEnvMode::Worktree,
                true,
                Some("/data/projects/pinball-stats"),
                Some("/data/projects/"),
                false,
            ),
            ThreadEnvMode::Local
        );
        assert_eq!(
            resolve_new_thread_env_mode(
                ThreadEnvMode::Worktree,
                true,
                Some("C:\\Data\\Projects\\Pinball-Stats"),
                Some("c:/data/projects"),
                false,
            ),
            ThreadEnvMode::Local
        );
    }

    #[test]
    fn keeps_the_configured_default_once_the_project_has_a_thread_or_is_not_new() {
        let root = Some("/data/projects/");
        let pinball = Some("/data/projects/pinball-stats");
        let mode = |workspace, root, has_threads| {
            resolve_new_thread_env_mode(ThreadEnvMode::Worktree, true, workspace, root, has_threads)
        };
        assert_eq!(mode(pinball, root, true), ThreadEnvMode::Worktree);
        assert_eq!(
            mode(Some("/data/projects"), root, false),
            ThreadEnvMode::Worktree
        );
        assert_eq!(
            mode(Some("/data/projects/a/nested"), root, false),
            ThreadEnvMode::Worktree
        );
        assert_eq!(
            mode(Some("/data/projects-old/a"), root, false),
            ThreadEnvMode::Worktree
        );
        assert_eq!(mode(pinball, None, false), ThreadEnvMode::Worktree);
    }

    #[test]
    fn a_setting_that_is_not_the_environment_keeps_worktree_mode() {
        assert_eq!(
            resolve_new_thread_env_mode(
                ThreadEnvMode::Worktree,
                false,
                Some("/data/projects/pinball-stats"),
                Some("/data/projects/"),
                false,
            ),
            ThreadEnvMode::Worktree
        );
    }
}
