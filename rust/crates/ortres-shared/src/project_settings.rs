#![allow(dead_code)]
//! Port of `packages/shared/src/projectSettings.ts`, plus the constants it imports from
//! `packages/contracts` (`settings.ts`, `t3ProjectFile.ts`).
//!
//! Settings stay JSON, as in `server_settings`; JSON has no `undefined`, so an absent key is the
//! TS `undefined`.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use ortres_paths::normalize_project_path_for_comparison;

use crate::server_settings::{
    FallbackTextGenerationOptions, ModelSelection, ServerSettings, TextGenerationFallback,
    fallback_text_generation_model_selection, has_custom_model,
    resolve_project_provider_instance_enabled, resolve_text_generation_selection_enabled,
};

/// `PROJECT_SCOPED_SERVER_SETTING_KEYS`
pub const PROJECT_SCOPED_SERVER_SETTING_KEYS: [&str; 27] = [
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
];

/// A key of `PROJECT_FILE_BACKED_SETTINGS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectFileBackedSettingKey {
    DefaultThreadEnvMode,
    WorktreeSubmodules,
}

impl ProjectFileBackedSettingKey {
    pub const ALL: [Self; 2] = [Self::DefaultThreadEnvMode, Self::WorktreeSubmodules];

    /// The setting's key, which is also its `field` in the project file.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DefaultThreadEnvMode => "defaultThreadEnvMode",
            Self::WorktreeSubmodules => "worktreeSubmodules",
        }
    }

    fn built_in(self) -> &'static str {
        match self {
            Self::DefaultThreadEnvMode => "local",
            Self::WorktreeSubmodules => "recursive",
        }
    }
}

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

/// `ProjectSettingSources`, by setting key.
pub type ProjectSettingSources = BTreeMap<&'static str, ProjectSettingSource>;

/// `ProjectSettingsOverrides`
pub type ProjectSettingsOverrides = Map<String, Value>;

/// `ResolvedProjectSettings`
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedProjectSettings {
    pub settings: ServerSettings,
    pub sources: ProjectSettingSources,
    pub overrides: ProjectSettingsOverrides,
}

/// `ENVIRONMENT_SOURCES`
fn environment_sources() -> ProjectSettingSources {
    PROJECT_SCOPED_SERVER_SETTING_KEYS
        .into_iter()
        .map(|key| (key, ProjectSettingSource::Environment))
        .collect()
}

/// `ThreadEnvMode`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadEnvMode {
    Local,
    Worktree,
}

impl ThreadEnvMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Worktree => "worktree",
        }
    }
}

/// `hasProjectSettingsOverrides`, over the `projectSettingsOverrides` record.
/// JSON has no `undefined`, so a key present in an entry is an override; an empty entry is not.
pub fn has_project_settings_overrides(overrides: &Map<String, Value>) -> bool {
    overrides
        .values()
        .any(|entry| entry.as_object().is_some_and(|object| !object.is_empty()))
}

/// Legacy aggregate fields apply only until folded into overrides, so stale values cannot undo
/// later resets.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LegacyProjectSettingsFields {
    pub default_model_selection: Option<ModelSelection>,
    pub default_thread_env_mode: Option<ThreadEnvMode>,
}

/// `resolveProjectSettings`. `project_file` is `None` when the caller did not pass one, and
/// `Some(None)` when the project has no file.
pub fn resolve_project_settings(
    settings: &ServerSettings,
    project_id: Option<&str>,
    project: Option<&LegacyProjectSettingsFields>,
    project_file: Option<Option<&Map<String, Value>>>,
) -> ResolvedProjectSettings {
    let resolved = resolve_project_overrides(settings, project_id, project);
    match project_file {
        None => resolved,
        Some(project_file) => apply_project_file(resolved, project_file),
    }
}

/// `applyProjectFile`
fn apply_project_file(
    mut resolved: ResolvedProjectSettings,
    project_file: Option<&Map<String, Value>>,
) -> ResolvedProjectSettings {
    for key in ProjectFileBackedSettingKey::ALL {
        if resolved.settings.get(key.as_str()) != Some(&Value::Null) {
            continue;
        }
        let (value, source) = resolve_project_file_backed_setting(key, &Value::Null, project_file);
        resolved.settings.insert(key.as_str().to_owned(), value);
        resolved.sources.insert(key.as_str(), source);
    }
    resolved
}

/// `resolveProjectFileBackedSetting`
pub fn resolve_project_file_backed_setting(
    key: ProjectFileBackedSettingKey,
    setting: &Value,
    project_file: Option<&Map<String, Value>>,
) -> (Value, ProjectSettingSource) {
    if !setting.is_null() {
        return (setting.clone(), ProjectSettingSource::Environment);
    }
    match project_file.and_then(|file| file.get(key.as_str())) {
        None => (
            Value::from(key.built_in()),
            ProjectSettingSource::Environment,
        ),
        Some(from_file) => (from_file.clone(), ProjectSettingSource::TJson),
    }
}

fn string_field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Whether the project's own value for `key` can be used.
fn is_override_usable(
    settings: &ServerSettings,
    project_id: Option<&str>,
    key: &str,
    value: &Value,
) -> bool {
    if value.is_null() {
        return true;
    }
    let instance_id = string_field(value, "instanceId");
    if key == "textGenerationModelSelection" {
        return resolve_text_generation_selection_enabled(settings, project_id, instance_id);
    }
    if key != "defaultModelSelection" {
        return true;
    }
    if !resolve_project_provider_instance_enabled(settings, project_id, instance_id) {
        return false;
    }
    // Clients resolve a hidden model to the catalog's first visible one, so a
    // hidden project default would silently pick a model nobody chose.
    // Custom models stay visible even when listed as hidden, as in the clients.
    let model = string_field(value, "model");
    let is_hidden = settings
        .get("providerModelPreferences")
        .and_then(|preferences| {
            preferences
                .get(instance_id)?
                .get("hiddenModels")?
                .as_array()
        })
        .is_some_and(|hidden| hidden.iter().any(|hidden| hidden.as_str() == Some(model)));
    let custom_models = settings.get("providerInstances").and_then(|instances| {
        instances
            .get(instance_id)?
            .get("config")?
            .get("customModels")
    });
    !is_hidden || has_custom_model(custom_models, model)
}

/// `resolveProjectOverrides`
fn resolve_project_overrides(
    settings: &ServerSettings,
    project_id: Option<&str>,
    project: Option<&LegacyProjectSettingsFields>,
) -> ResolvedProjectSettings {
    let is_folded = settings
        .get("projectSettingsFolded")
        .and_then(Value::as_bool)
        == Some(true);
    let mut overrides = ProjectSettingsOverrides::new();
    if let Some(project) = project.filter(|_| !is_folded) {
        if let Some(selection) = &project.default_model_selection
            && let Ok(selection) = serde_json::to_value(selection)
        {
            overrides.insert("defaultModelSelection".to_owned(), selection);
        }
        if let Some(mode) = project.default_thread_env_mode {
            overrides.insert("defaultThreadEnvMode".to_owned(), mode.as_str().into());
        }
    }
    if let Some(stored) = project_id
        .and_then(|project_id| settings.get("projectSettingsOverrides")?.get(project_id))
        .and_then(Value::as_object)
    {
        overrides.extend(stored.clone());
    }
    let mut sources = environment_sources();
    let mut effective = settings.clone();
    if overrides.is_empty() {
        return ResolvedProjectSettings {
            settings: effective,
            sources,
            overrides,
        };
    }
    for key in PROJECT_SCOPED_SERVER_SETTING_KEYS {
        let Some(value) = overrides.get(key) else {
            continue;
        };
        if !is_override_usable(settings, project_id, key, value) {
            continue;
        }
        effective.insert(key.to_owned(), value.clone());
        sources.insert(key, ProjectSettingSource::Project);
    }
    let text_generation_instance = effective
        .get("textGenerationModelSelection")
        .map_or("", |selection| string_field(selection, "instanceId"));
    if !resolve_text_generation_selection_enabled(settings, project_id, text_generation_instance) {
        let default_model_selection = effective
            .get("defaultModelSelection")
            .and_then(|selection| serde_json::from_value(selection.clone()).ok());
        let no_instances = Map::new();
        let fallback = fallback_text_generation_model_selection(
            settings
                .get("providerInstances")
                .and_then(Value::as_object)
                .unwrap_or(&no_instances),
            |instance_id, _, _| {
                resolve_project_provider_instance_enabled(settings, project_id, instance_id)
            },
            &FallbackTextGenerationOptions {
                include_configured_instances: Some(true),
                default_model_selection: default_model_selection.as_ref(),
                policy: text_generation_fallback(settings),
                inference_servers: settings.get("inferenceServers").and_then(Value::as_object),
            },
        );
        if let Some(fallback) = fallback
            && let Ok(fallback) = serde_json::to_value(fallback)
        {
            effective.insert("textGenerationModelSelection".to_owned(), fallback);
        }
    }
    ResolvedProjectSettings {
        settings: effective,
        sources,
        overrides,
    }
}

/// `settings.textGenerationFallback`, whose decoding default is "local".
fn text_generation_fallback(settings: &ServerSettings) -> TextGenerationFallback {
    match settings
        .get("textGenerationFallback")
        .and_then(Value::as_str)
    {
        Some("any") => TextGenerationFallback::Any,
        Some("none") => TextGenerationFallback::None,
        _ => TextGenerationFallback::Local,
    }
}

/// The input of `resolveNewThreadEnvMode`.
#[derive(Debug, Clone, Copy)]
pub struct NewThreadEnvModeInput<'a> {
    /// Resolved with a project file, so its `defaultThreadEnvMode` is never null.
    pub project_settings: &'a ResolvedProjectSettings,
    pub workspace_root: Option<&'a str>,
    pub new_projects_root: Option<&'a str>,
    pub project_has_threads: bool,
}

/// New name-only projects use their checkout until the first thread, even when the default is
/// worktree.
pub fn resolve_new_thread_env_mode(input: &NewThreadEnvModeInput<'_>) -> ThreadEnvMode {
    let ResolvedProjectSettings {
        settings, sources, ..
    } = input.project_settings;
    let configured = match settings.get("defaultThreadEnvMode").and_then(Value::as_str) {
        Some("worktree") => ThreadEnvMode::Worktree,
        _ => ThreadEnvMode::Local,
    };
    let (Some(workspace_root), Some(new_projects_root)) =
        (input.workspace_root, input.new_projects_root)
    else {
        return configured;
    };
    if configured == ThreadEnvMode::Local
        || input.project_has_threads
        || sources.get("defaultThreadEnvMode") != Some(&ProjectSettingSource::Environment)
    {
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

/// `clearProjectSettingsOverrides`: the project's entry without `keys`, or `None` when the project
/// has no entry or nothing remains of it.
pub fn clear_project_settings_overrides(
    settings: &ServerSettings,
    project_id: &str,
    keys: &[&str],
) -> Option<ProjectSettingsOverrides> {
    let mut next = settings
        .get("projectSettingsOverrides")?
        .get(project_id)?
        .as_object()?
        .clone();
    for key in keys {
        next.shift_remove(*key);
    }
    (!next.is_empty()).then_some(next)
}

/// `WorktreeCleanupRules`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeCleanupRules {
    pub worktree_keep_when: String,
    pub worktree_after_days: Option<i64>,
    pub worktree_settled_after_days: Option<i64>,
    pub worktree_on_merge: bool,
    pub worktree_on_delete: bool,
    pub worktree_unchanged: bool,
}

impl WorktreeCleanupRules {
    /// Reads the rules out of a decoded record; absent fields take the schema's decoding defaults.
    fn read(record: Option<&Value>) -> Self {
        let field = |key: &str| record.and_then(|record| record.get(key));
        let days = |key: &str| field(key).and_then(Value::as_i64);
        let flag = |key: &str| field(key).and_then(Value::as_bool) == Some(true);
        Self {
            worktree_keep_when: field("worktreeKeepWhen")
                .and_then(Value::as_str)
                .unwrap_or("uncommitted-changes")
                .to_owned(),
            worktree_after_days: days("worktreeAfterDays"),
            worktree_settled_after_days: days("worktreeSettledAfterDays"),
            worktree_on_merge: flag("worktreeOnMerge"),
            worktree_on_delete: flag("worktreeOnDelete"),
            worktree_unchanged: flag("worktreeUnchanged"),
        }
    }
}

/// `resolveWorktreeCleanup`
pub fn resolve_worktree_cleanup(
    settings: &ServerSettings,
    project_id: Option<&str>,
) -> WorktreeCleanupRules {
    let resolved = resolve_project_settings(settings, project_id, None, None);
    let policy = resolved.settings.get("worktreeCleanup");
    let machine = WorktreeCleanupRules::read(settings.get("storageCleanup"));
    match policy.and_then(|policy| policy.get("mode")?.as_str()) {
        Some("custom") => WorktreeCleanupRules::read(policy.and_then(|policy| policy.get("rules"))),
        Some("off") => WorktreeCleanupRules {
            worktree_keep_when: machine.worktree_keep_when,
            worktree_after_days: None,
            worktree_settled_after_days: None,
            worktree_on_merge: false,
            worktree_on_delete: false,
            worktree_unchanged: false,
        },
        _ => machine,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::server_settings::default_text_generation_model_selection;
    use crate::server_settings_pick_override_keys::apply_server_settings_patch;

    const PROJECT: &str = "project-a";
    const OTHER_PROJECT: &str = "project-b";

    fn map(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    /// `{ ...DEFAULT_SERVER_SETTINGS, ...overrides }`, with the fields these functions read.
    fn settings(overrides: Value) -> ServerSettings {
        let mut settings = map(json!({
            "favorites": null,
            "providerModelPreferences": null,
            "modelUsage": [],
            "worktreeCleanup": null,
            "storageCleanup": {
                "worktreeKeepWhen": "uncommitted-changes",
                "worktreeAfterDays": null,
                "worktreeSettledAfterDays": null,
                "worktreeOnMerge": false,
                "worktreeOnDelete": false,
                "worktreeUnchanged": false,
                "browserArtifactsAfterDays": null,
                "logsAfterDays": null,
            },
            "worktreesDirectory": "",
            "previousWorktreesDirectories": [],
            "speechProjectCustomWords": [],
            "defaultAutoPull": false,
            "defaultModelSelection": null,
            "defaultRuntimeMode": "full-access",
            "defaultThreadEnvMode": null,
            "worktreeSubmodules": null,
            "projectSettingsOverrides": {},
            "projectSettingsFolded": false,
            "sidebarAutoSettleAfterDays": 3,
            "providerInstances": {},
            "textGenerators": {},
            "inferenceServers": {},
            "textGenerationFallback": "local",
            "textGenerationModelSelection": default_text_generation_model_selection(),
        }));
        settings.extend(map(overrides));
        settings
    }

    fn patched(current: &ServerSettings, patch: Value) -> ServerSettings {
        apply_server_settings_patch(current, &map(patch))
    }

    fn resolve(settings: &ServerSettings, project_id: &str) -> ResolvedProjectSettings {
        resolve_project_settings(settings, Some(project_id), None, None)
    }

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
    fn ignores_an_override_left_undefined() {
        let settings = settings(json!({
            "defaultRuntimeMode": "full-access",
            "projectSettingsOverrides": { PROJECT: {} },
        }));
        let resolved = resolve(&settings, PROJECT);
        assert_eq!(resolved.settings["defaultRuntimeMode"], "full-access");
        assert_eq!(
            resolved.sources["defaultRuntimeMode"],
            ProjectSettingSource::Environment
        );
        assert!(!has_project_settings_overrides(&map(
            json!({ PROJECT: {} })
        )));
        assert!(has_project_settings_overrides(&map(
            json!({ PROJECT: { "defaultModelSelection": null } })
        )));
    }

    #[test]
    fn applies_overrides_per_key_and_reports_their_source() {
        let settings = patched(
            &settings(json!({})),
            json!({
                "defaultAutoPull": true,
                "sidebarAutoSettleAfterDays": 3,
                "projectSettingsOverrides": {
                    PROJECT: { "defaultAutoPull": false, "sidebarAutoSettleAfterDays": null },
                },
            }),
        );
        let resolved = resolve(&settings, PROJECT);
        assert_eq!(resolved.settings["defaultAutoPull"], false);
        assert_eq!(
            resolved.settings.get("sidebarAutoSettleAfterDays"),
            Some(&Value::Null)
        );
        assert_eq!(
            resolved.settings["defaultThreadEnvMode"],
            settings["defaultThreadEnvMode"]
        );
        let source = |key: &str| resolved.sources[key];
        assert_eq!(source("defaultAutoPull"), ProjectSettingSource::Project);
        assert_eq!(
            source("sidebarAutoSettleAfterDays"),
            ProjectSettingSource::Project
        );
        assert_eq!(
            source("defaultThreadEnvMode"),
            ProjectSettingSource::Environment
        );
        assert_eq!(
            resolve(&settings, OTHER_PROJECT).settings["defaultAutoPull"],
            true
        );
    }

    // The TS default settings leave the codex instance unconfigured, which is off since the
    // providers stopped turning themselves on; this case needs it on to say anything.
    #[test]
    fn honours_the_aggregates_own_fields_only_until_they_are_folded() {
        let aggregate_model = json!({ "instanceId": "codex", "model": "gpt-5.5" });
        let project = LegacyProjectSettingsFields {
            default_model_selection: serde_json::from_value(aggregate_model.clone()).ok(),
            default_thread_env_mode: Some(ThreadEnvMode::Local),
        };
        let resolve_with = |overrides: Value| {
            let mut settings = settings(json!({
                "providerInstances": { "codex": { "driver": "codex", "enabled": true } },
            }));
            settings.extend(map(overrides));
            resolve_project_settings(&settings, Some(PROJECT), Some(&project), None)
        };
        let unfolded = resolve_with(json!({ "projectSettingsFolded": false }));
        assert_eq!(unfolded.settings["defaultModelSelection"], aggregate_model);
        assert_eq!(unfolded.settings["defaultThreadEnvMode"], "local");
        assert_eq!(
            unfolded.sources["defaultModelSelection"],
            ProjectSettingSource::Project
        );
        let overridden = resolve_with(json!({
            "projectSettingsFolded": false,
            "projectSettingsOverrides": { PROJECT: { "defaultThreadEnvMode": "worktree" } },
        }));
        assert_eq!(overridden.settings["defaultThreadEnvMode"], "worktree");
        let folded = resolve_with(json!({ "projectSettingsFolded": true }));
        assert_eq!(folded.settings["defaultModelSelection"], Value::Null);
        assert_eq!(
            folded.sources["defaultModelSelection"],
            ProjectSettingSource::Environment
        );
    }

    #[test]
    fn keeps_the_environment_default_model_when_the_overrides_provider_is_disabled() {
        let settings = patched(
            &settings(json!({})),
            json!({
                "providerInstances": {
                    "claudeAgent": { "driver": "claudeAgent", "enabled": false },
                },
                "projectSettingsOverrides": {
                    PROJECT: {
                        "defaultModelSelection": { "instanceId": "claudeAgent", "model": "opus" },
                    },
                },
            }),
        );
        let resolved = resolve(&settings, PROJECT);
        assert_eq!(resolved.settings["defaultModelSelection"], Value::Null);
        assert_eq!(
            resolved.sources["defaultModelSelection"],
            ProjectSettingSource::Environment
        );
    }

    #[test]
    fn keeps_text_generation_in_place_under_local_models_only() {
        let settings = settings(json!({
            "textGenerationModelSelection": { "instanceId": "codex", "model": "gpt-5" },
            "projectSettingsOverrides": {
                PROJECT: { "providerInstances": { "codex": { "enabled": false } } },
            },
        }));
        assert_eq!(
            resolve(&settings, PROJECT).settings["textGenerationModelSelection"],
            settings["textGenerationModelSelection"]
        );
    }

    // The instance is turned on explicitly, for the reason above.
    #[test]
    fn resolves_a_project_default_model_against_the_environment_default() {
        let environment = ProjectSettingSource::Environment;
        let project = ProjectSettingSource::Project;
        for (hidden_models, custom_models, expected_model, expected_source) in [
            (
                json!(["gpt-5.6-terra", "gpt-5.6-sol"]),
                json!([]),
                "gpt-6.1-sol",
                environment,
            ),
            (json!(["gpt-5.6-terra"]), json!([]), "gpt-5.6-sol", project),
            (
                json!(["gpt-5.6-sol"]),
                json!(["gpt-5.6-sol"]),
                "gpt-5.6-sol",
                project,
            ),
        ] {
            let settings = patched(
                &settings(json!({})),
                json!({
                    "defaultModelSelection": { "instanceId": "codex", "model": "gpt-6.1-sol" },
                    "providerInstances": {
                        "codex": {
                            "driver": "codex",
                            "enabled": true,
                            "config": { "customModels": custom_models },
                        },
                    },
                    "providerModelPreferences": {
                        "codex": { "hiddenModels": hidden_models, "modelOrder": [] },
                    },
                    "projectSettingsOverrides": {
                        PROJECT: {
                            "defaultModelSelection": {
                                "instanceId": "codex",
                                "model": "gpt-5.6-sol",
                            },
                        },
                    },
                }),
            );
            let resolved = resolve(&settings, PROJECT);
            assert_eq!(
                resolved.settings["defaultModelSelection"]["model"],
                expected_model
            );
            assert_eq!(resolved.sources["defaultModelSelection"], expected_source);
            assert_eq!(
                resolved.overrides["defaultModelSelection"]["model"],
                "gpt-5.6-sol"
            );
        }
    }

    // Both instances are turned on explicitly, for the reason above.
    #[test]
    fn moves_text_generation_off_an_instance_the_project_turned_off() {
        let settings = settings(json!({
            "textGenerationFallback": "any",
            "textGenerationModelSelection": { "instanceId": "codex", "model": "gpt-5" },
            "providerInstances": {
                "codex": { "driver": "codex", "enabled": true },
                "claudeAgent": { "driver": "claudeAgent", "enabled": true },
            },
            "projectSettingsOverrides": {
                PROJECT: { "providerInstances": { "codex": { "enabled": false } } },
            },
        }));
        assert_eq!(
            resolve(&settings, PROJECT).settings["textGenerationModelSelection"]["instanceId"],
            "claudeAgent"
        );
        assert_eq!(
            resolve(&settings, OTHER_PROJECT).settings["textGenerationModelSelection"],
            settings["textGenerationModelSelection"]
        );
    }

    // The configured instance is turned on explicitly, for the reason above.
    #[test]
    fn falls_back_to_a_configured_instance_when_every_built_in_one_is_off() {
        let settings = settings(json!({
            "textGenerationFallback": "any",
            "textGenerationModelSelection": { "instanceId": "codex", "model": "gpt-5" },
            "providerInstances": {
                "codex_work": { "driver": "codex", "enabled": true, "config": {} },
            },
            "projectSettingsOverrides": {
                PROJECT: {
                    "providerInstances": {
                        "codex": { "enabled": false },
                        "claudeAgent": { "enabled": false },
                    },
                },
            },
        }));
        assert_eq!(
            resolve(&settings, PROJECT).settings["textGenerationModelSelection"]["instanceId"],
            "codex_work"
        );
    }

    #[test]
    fn walks_project_override_environment_value_file_then_built_in() {
        let file = map(json!({ "defaultThreadEnvMode": "worktree" }));
        let empty_file = Map::new();
        let check = |overrides: Value, file: Option<&Map<String, Value>>, mode: &str, source| {
            let resolved =
                resolve_project_settings(&settings(overrides), Some(PROJECT), None, Some(file));
            assert_eq!(resolved.settings["defaultThreadEnvMode"], mode);
            assert_eq!(resolved.sources["defaultThreadEnvMode"], source);
        };
        check(
            json!({ "projectSettingsOverrides": { PROJECT: { "defaultThreadEnvMode": "local" } } }),
            Some(&file),
            "local",
            ProjectSettingSource::Project,
        );
        check(
            json!({ "defaultThreadEnvMode": "local" }),
            Some(&file),
            "local",
            ProjectSettingSource::Environment,
        );
        check(
            json!({}),
            Some(&file),
            "worktree",
            ProjectSettingSource::TJson,
        );
        check(json!({}), None, "local", ProjectSettingSource::Environment);
        check(
            json!({ "projectSettingsOverrides": { PROJECT: { "defaultThreadEnvMode": null } } }),
            Some(&file),
            "worktree",
            ProjectSettingSource::TJson,
        );
        check(
            json!({}),
            Some(&empty_file),
            "local",
            ProjectSettingSource::Environment,
        );
    }

    fn worktree_environment() -> ResolvedProjectSettings {
        resolve_project_settings(
            &settings(json!({ "defaultThreadEnvMode": "worktree" })),
            Some(PROJECT),
            None,
            Some(None),
        )
    }

    fn new_project(project_settings: &ResolvedProjectSettings) -> NewThreadEnvModeInput<'_> {
        NewThreadEnvModeInput {
            project_settings,
            workspace_root: Some("/data/projects/pinball-stats"),
            new_projects_root: Some("/data/projects/"),
            project_has_threads: false,
        }
    }

    #[test]
    fn starts_a_new_projects_first_thread_in_its_checkout() {
        let environment = worktree_environment();
        let input = new_project(&environment);
        assert_eq!(resolve_new_thread_env_mode(&input), ThreadEnvMode::Local);
        assert_eq!(
            resolve_new_thread_env_mode(&NewThreadEnvModeInput {
                workspace_root: Some("C:\\Data\\Projects\\Pinball-Stats"),
                new_projects_root: Some("c:/data/projects"),
                ..input
            }),
            ThreadEnvMode::Local
        );
    }

    #[test]
    fn keeps_the_configured_default_once_the_project_has_a_thread_or_is_not_new() {
        let environment = worktree_environment();
        let input = new_project(&environment);
        let at = |workspace_root| NewThreadEnvModeInput {
            workspace_root: Some(workspace_root),
            ..input
        };
        for input in [
            NewThreadEnvModeInput {
                project_has_threads: true,
                ..input
            },
            at("/data/projects"),
            at("/data/projects/a/nested"),
            at("/data/projects-old/a"),
            NewThreadEnvModeInput {
                new_projects_root: None,
                ..input
            },
        ] {
            assert_eq!(resolve_new_thread_env_mode(&input), ThreadEnvMode::Worktree);
        }
    }

    #[test]
    fn lets_a_project_override_or_a_project_file_keep_worktree_mode() {
        let file = map(json!({ "defaultThreadEnvMode": "worktree" }));
        for project_settings in [
            resolve_project_settings(
                &settings(json!({
                    "projectSettingsOverrides": {
                        PROJECT: { "defaultThreadEnvMode": "worktree" },
                    },
                })),
                Some(PROJECT),
                None,
                Some(None),
            ),
            resolve_project_settings(&settings(json!({})), Some(PROJECT), None, Some(Some(&file))),
        ] {
            assert_eq!(
                resolve_new_thread_env_mode(&new_project(&project_settings)),
                ThreadEnvMode::Worktree
            );
        }
    }

    fn overrides(settings: &ServerSettings) -> &Map<String, Value> {
        settings["projectSettingsOverrides"].as_object().unwrap()
    }

    #[test]
    fn a_patch_replaces_an_entry_removes_it_with_null_and_drops_empty_entries() {
        let first = patched(
            &settings(json!({})),
            json!({
                "projectSettingsOverrides": {
                    PROJECT: { "defaultAutoPull": true, "enableAgentBrowserAccess": false },
                    OTHER_PROJECT: { "defaultAutoPull": false },
                },
            }),
        );
        assert!(has_project_settings_overrides(overrides(&first)));
        let replaced = patched(
            &first,
            json!({
                "projectSettingsOverrides": { PROJECT: { "enableAgentBrowserAccess": false } },
            }),
        );
        assert_eq!(
            overrides(&replaced)[PROJECT],
            json!({ "enableAgentBrowserAccess": false })
        );
        assert_eq!(
            overrides(&replaced)[OTHER_PROJECT],
            json!({ "defaultAutoPull": false })
        );
        let emptied = patched(
            &replaced,
            json!({ "projectSettingsOverrides": { PROJECT: {} } }),
        );
        assert_eq!(overrides(&emptied).get(PROJECT), None);
        let removed = patched(
            &replaced,
            json!({ "projectSettingsOverrides": { PROJECT: null } }),
        );
        assert_eq!(
            removed["projectSettingsOverrides"],
            json!({ OTHER_PROJECT: { "defaultAutoPull": false } })
        );
        assert!(!has_project_settings_overrides(overrides(&settings(
            json!({})
        ))));
    }

    #[test]
    fn derives_the_legacy_per_key_maps_from_the_generic_record() {
        let settings = patched(
            &settings(json!({})),
            json!({
                "projectSettingsOverrides": {
                    PROJECT: { "defaultAutoPull": true, "enableAgentBrowserAccess": false },
                    OTHER_PROJECT: { "defaultProjectScripts": [] },
                },
            }),
        );
        assert_eq!(
            settings["projectAutoPullOverrides"],
            json!({ PROJECT: true })
        );
        assert_eq!(
            settings["projectAgentBrowserAccessOverrides"],
            json!({ PROJECT: false })
        );
        assert_eq!(
            settings["projectScriptOverrides"],
            json!({ OTHER_PROJECT: [] })
        );
    }

    #[test]
    fn translates_legacy_per_key_patches_into_the_generic_record() {
        let written = patched(
            &settings(json!({})),
            json!({
                "projectAutoPullOverrides": { PROJECT: true },
                "projectAgentBrowserAccessOverrides": { PROJECT: false, OTHER_PROJECT: true },
            }),
        );
        assert_eq!(
            written["projectSettingsOverrides"],
            json!({
                PROJECT: { "defaultAutoPull": true, "enableAgentBrowserAccess": false },
                OTHER_PROJECT: { "enableAgentBrowserAccess": true },
            })
        );
        let cleared = patched(
            &written,
            json!({
                "projectAgentBrowserAccessOverrides": { PROJECT: null, OTHER_PROJECT: null },
            }),
        );
        assert_eq!(
            cleared["projectSettingsOverrides"],
            json!({ PROJECT: { "defaultAutoPull": true } })
        );
    }

    #[test]
    fn lets_a_canonical_entry_win_over_a_legacy_map_for_the_same_project() {
        let current = patched(
            &settings(json!({})),
            json!({ "projectSettingsOverrides": { PROJECT: { "defaultAutoPull": true } } }),
        );
        let next = patched(
            &current,
            json!({
                "projectSettingsOverrides": { PROJECT: { "defaultThreadEnvMode": "local" } },
                "projectAutoPullOverrides": { PROJECT: true, OTHER_PROJECT: false },
            }),
        );
        assert_eq!(
            next["projectSettingsOverrides"],
            json!({
                PROJECT: { "defaultThreadEnvMode": "local" },
                OTHER_PROJECT: { "defaultAutoPull": false },
            })
        );
    }

    #[test]
    fn inherits_machine_rules_disables_one_project_and_keeps_custom_rules_isolated() {
        let machine = patched(
            &settings(json!({})),
            json!({
                "storageCleanup": {
                    "worktreeAfterDays": 8,
                    "worktreeSettledAfterDays": 2,
                    "worktreeKeepWhen": "any-local-files",
                    "worktreeOnDelete": true,
                    "logsAfterDays": 3,
                },
            }),
        );
        let inherited = resolve_worktree_cleanup(&machine, Some(PROJECT));
        assert_eq!(inherited.worktree_settled_after_days, Some(2));
        assert_eq!(inherited.worktree_keep_when, "any-local-files");
        let off = patched(
            &machine,
            json!({
                "projectSettingsOverrides": { PROJECT: { "worktreeCleanup": { "mode": "off" } } },
            }),
        );
        assert_eq!(
            resolve_worktree_cleanup(&off, Some(PROJECT)),
            WorktreeCleanupRules {
                worktree_keep_when: "any-local-files".to_owned(),
                worktree_after_days: None,
                worktree_settled_after_days: None,
                worktree_on_merge: false,
                worktree_on_delete: false,
                worktree_unchanged: false,
            }
        );
        assert_eq!(
            resolve_worktree_cleanup(&off, Some(OTHER_PROJECT)),
            inherited
        );
        let custom = patched(
            &off,
            json!({
                "projectSettingsOverrides": {
                    PROJECT: {
                        "worktreeCleanup": {
                            "mode": "custom",
                            "rules": {
                                "worktreeKeepWhen": "any-local-files",
                                "worktreeAfterDays": 15,
                                "worktreeSettledAfterDays": 0,
                                "worktreeOnMerge": false,
                                "worktreeOnDelete": true,
                                "worktreeUnchanged": false,
                            },
                        },
                    },
                },
            }),
        );
        let rules = resolve_worktree_cleanup(&custom, Some(PROJECT));
        assert_eq!(rules.worktree_after_days, Some(15));
        assert_eq!(rules.worktree_settled_after_days, Some(0));
        assert_eq!(
            resolve_worktree_cleanup(&custom, Some(OTHER_PROJECT)),
            inherited
        );
        assert_eq!(custom["storageCleanup"]["logsAfterDays"], 3);
        let cleared = clear_project_settings_overrides(&custom, PROJECT, &["worktreeCleanup"]);
        assert_eq!(cleared, None);
        let reset = patched(
            &custom,
            json!({ "projectSettingsOverrides": { PROJECT: cleared } }),
        );
        assert_eq!(resolve_worktree_cleanup(&reset, Some(PROJECT)), inherited);
    }

    #[test]
    fn completes_partial_machine_custom_rules_and_preserves_them_across_edits() {
        let initial = patched(
            &settings(json!({})),
            json!({
                "storageCleanup": {
                    "worktreeAfterDays": 8,
                    "worktreeSettledAfterDays": 0,
                    "worktreeOnDelete": true,
                },
            }),
        );
        let custom = patched(
            &initial,
            json!({ "worktreeCleanup": { "mode": "custom", "rules": { "worktreeOnMerge": true } } }),
        );
        let edited = patched(
            &custom,
            json!({ "worktreeCleanup": { "mode": "custom", "rules": { "worktreeAfterDays": 15 } } }),
        );
        assert_eq!(
            resolve_worktree_cleanup(&edited, None),
            WorktreeCleanupRules {
                worktree_keep_when: "uncommitted-changes".to_owned(),
                worktree_after_days: Some(15),
                worktree_settled_after_days: Some(0),
                worktree_on_merge: true,
                worktree_on_delete: true,
                worktree_unchanged: false,
            }
        );
        let reset = patched(&edited, json!({ "worktreeCleanup": null }));
        assert_eq!(
            resolve_worktree_cleanup(&reset, None).worktree_after_days,
            Some(8)
        );
    }

    #[test]
    fn keeps_project_speech_vocabulary_on_its_project_and_clears_it_to_inherit() {
        let words = json!([{ "term": "Effect", "aliases": ["a fact"] }]);
        let settings = patched(
            &settings(json!({})),
            json!({ "projectSettingsOverrides": { PROJECT: { "speechProjectCustomWords": words } } }),
        );
        assert_eq!(
            resolve(&settings, PROJECT).settings["speechProjectCustomWords"],
            words
        );
        assert_eq!(
            resolve(&settings, OTHER_PROJECT).settings["speechProjectCustomWords"],
            json!([])
        );
        let cleared =
            clear_project_settings_overrides(&settings, PROJECT, &["speechProjectCustomWords"]);
        let restored = patched(
            &settings,
            json!({ "projectSettingsOverrides": { PROJECT: cleared } }),
        );
        assert_eq!(
            resolve(&restored, PROJECT).settings["speechProjectCustomWords"],
            json!([])
        );
    }

    #[test]
    fn clearing_keeps_the_other_keys_of_the_entry() {
        let settings = settings(json!({
            "projectSettingsOverrides": {
                PROJECT: { "worktreeCleanup": { "mode": "off" }, "defaultAutoPull": false },
            },
        }));
        assert_eq!(
            clear_project_settings_overrides(&settings, PROJECT, &["worktreeCleanup"]),
            Some(map(json!({ "defaultAutoPull": false })))
        );
        assert_eq!(
            clear_project_settings_overrides(&settings, OTHER_PROJECT, &["worktreeCleanup"]),
            None
        );
    }
}
