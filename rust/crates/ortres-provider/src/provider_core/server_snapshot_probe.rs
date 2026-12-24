#![allow(dead_code)]

//! Port of `packages/provider-core/src/server/snapshotProbe.ts`: the snapshot builders. The probe
//! runner and the version parsers are in `server_status`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures::future::{BoxFuture, Either, select};
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use crate::custom_models::read_custom_model_entries;
use crate::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::{
    VersionAdvisoryInput, create_provider_version_advisory,
};
use crate::server_status::{CommandResult, SpawnAndCollectFn};

pub const AUTH_PROBE_TIMEOUT_MS: u64 = 10_000;

/// `Effect.sleep`.
pub type Sleep = Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>;

/// `Effect.timeoutOption`: `None` when `run` does not end within `timeout_ms`.
pub async fn timeout_option<T>(
    sleep: &Sleep,
    timeout_ms: u64,
    run: impl Future<Output = T>,
) -> Option<T> {
    let deadline = sleep(Duration::from_millis(timeout_ms));
    match select(std::pin::pin!(run), deadline).await {
        Either::Left((output, _)) => Some(output),
        Either::Right(_) => None,
    }
}

/// `spawnAndCollect` with the clock of its timeouts.
#[derive(Clone)]
pub struct ProbeCommands {
    pub spawn_and_collect: SpawnAndCollectFn,
    pub sleep: Sleep,
}

impl ProbeCommands {
    /// Runs one command; `None` when it does not end within `timeout_ms`.
    pub async fn run(
        &self,
        command: &str,
        args: &[&str],
        environment: &HashMap<String, String>,
        cwd: Option<&str>,
        timeout_ms: u64,
    ) -> Option<Result<CommandResult, String>> {
        let run = (self.spawn_and_collect)(
            command.to_owned(),
            args.iter().map(|arg| (*arg).to_owned()).collect(),
            environment.clone(),
            cwd.map(str::to_owned),
        );
        timeout_option(&self.sleep, timeout_ms, run).await
    }
}

/// `COMPACT_SLASH_COMMAND`.
pub fn compact_slash_command() -> Value {
    json!({
        "name": "compact",
        "description": "Summarize the conversation and reduce context usage",
    })
}

/// `ProviderProbeResult`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderProbeResult {
    pub installed: bool,
    pub version: Option<String>,
    /// `Exclude<ServerProviderState, "disabled">`.
    pub status: &'static str,
    /// `ServerProviderAuth`.
    pub auth: Value,
    pub message: Option<String>,
    /// `ServerProviderUsageLimits`.
    pub usage_limits: Option<Value>,
}

/// `ServerProviderPresentation`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServerProviderPresentation {
    pub display_name: &'static str,
    pub badge_label: Option<&'static str>,
    pub show_interaction_mode_toggle: Option<bool>,
    pub reports_context_window: Option<bool>,
    pub supported_runtime_modes: Option<Vec<&'static str>>,
    pub supports_conversation_rollback: Option<bool>,
}

/// `nonEmptyTrimmed`.
pub fn non_empty_trimmed(value: Option<&str>) -> Option<String> {
    let trimmed = js_trim(value?);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// `providerModelsFromSettings` without `unavailableSlugs`, over `ServerProviderModel` and
/// `CustomModelSetting` values.
pub fn provider_models_from_settings(
    built_in_models: Vec<Value>,
    custom_models: &[Value],
    custom_model_capabilities: &Value,
) -> Vec<Value> {
    let entries = read_custom_model_entries(&json!(custom_models));
    if entries.is_empty() {
        return built_in_models;
    }
    let slug_of = |model: &Value| model["slug"].as_str().unwrap_or_default().to_owned();
    let mut seen: HashSet<String> = built_in_models.iter().map(slug_of).collect();
    let mut alias_to_slug = HashMap::new();
    for model in &built_in_models {
        for alias in model["aliases"].as_array().into_iter().flatten() {
            if let Some(alias) = alias.as_str().filter(|alias| !seen.contains(*alias)) {
                alias_to_slug
                    .entry(alias.to_owned())
                    .or_insert_with(|| slug_of(model));
            }
        }
    }

    let mut name_overrides = HashMap::new();
    for entry in entries.iter().filter(|entry| entry.name != entry.slug) {
        if seen.contains(&entry.slug) {
            name_overrides.insert(entry.slug.clone(), entry.name.clone());
        } else if let Some(successor) = alias_to_slug.get(&entry.slug) {
            name_overrides
                .entry(successor.clone())
                .or_insert_with(|| entry.name.clone());
        }
    }

    let mut models: Vec<Value> = built_in_models
        .into_iter()
        .map(|mut model| {
            if let Some(name) = name_overrides.get(&slug_of(&model))
                && let Some(fields) = model.as_object_mut()
            {
                fields.shift_remove("shortName");
                fields.insert("name".to_owned(), json!(name));
            }
            model
        })
        .collect();
    for entry in entries {
        if alias_to_slug.contains_key(&entry.slug) || !seen.insert(entry.slug.clone()) {
            continue;
        }
        models.push(json!({
            "slug": entry.slug,
            "name": entry.name,
            "isCustom": true,
            "capabilities": entry
                .capabilities
                .map_or_else(|| custom_model_capabilities.clone(), |value| json!(value)),
        }));
    }
    models
}

/// The input of `buildServerProvider`; `updateRequiredModels` and `skills` are left out.
pub struct BuildServerProviderInput<'a> {
    pub driver: Option<&'a str>,
    pub presentation: ServerProviderPresentation,
    pub enabled: bool,
    pub checked_at: &'a str,
    pub models: Vec<Value>,
    pub slash_commands: Vec<Value>,
    pub probe: ProviderProbeResult,
}

/// `buildServerProvider`: a `ServerProviderDraft`.
pub fn build_server_provider(input: BuildServerProviderInput<'_>) -> Map<String, Value> {
    let BuildServerProviderInput {
        presentation,
        probe,
        ..
    } = input;
    let version_advisory = input.driver.map(|driver| {
        json!(create_provider_version_advisory(VersionAdvisoryInput {
            driver,
            current_version: probe.version.as_deref(),
            latest_version: None,
            checked_at: Some(input.checked_at),
            maintenance_capabilities: None,
        }))
    });
    let status = if input.enabled {
        probe.status
    } else {
        "disabled"
    };
    let fields = [
        ("displayName", Some(json!(presentation.display_name))),
        (
            "supportsConversationRollback",
            presentation.supports_conversation_rollback.map(Value::from),
        ),
        (
            "badgeLabel",
            presentation
                .badge_label
                .filter(|label| !label.is_empty())
                .map(Value::from),
        ),
        (
            "showInteractionModeToggle",
            presentation.show_interaction_mode_toggle.map(Value::from),
        ),
        (
            "reportsContextWindow",
            presentation.reports_context_window.map(Value::from),
        ),
        (
            "supportedRuntimeModes",
            presentation.supported_runtime_modes.map(Value::from),
        ),
        ("enabled", Some(json!(input.enabled))),
        ("installed", Some(json!(probe.installed))),
        ("version", Some(json!(probe.version))),
        ("status", Some(json!(status))),
        ("auth", Some(probe.auth)),
        (
            "setup",
            Some(json!({ "canAuthenticate": false, "canInstall": false })),
        ),
        ("checkedAt", Some(json!(input.checked_at))),
        (
            "message",
            probe
                .message
                .filter(|message| !message.is_empty())
                .map(Value::from),
        ),
        ("models", Some(Value::from(input.models))),
        ("slashCommands", Some(Value::from(input.slash_commands))),
        ("skills", Some(json!([]))),
        ("usageLimits", probe.usage_limits),
        ("versionAdvisory", version_advisory),
    ];
    fields
        .into_iter()
        .filter_map(|(name, value)| Some((name.to_owned(), value?)))
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn built_ins() -> Vec<Value> {
        vec![
            json!({ "slug": "new", "name": "New", "shortName": "N", "aliases": ["old"], "isCustom": false }),
            json!({ "slug": "other", "name": "Other", "isCustom": false }),
        ]
    }

    #[test]
    fn keeps_the_built_in_models_without_custom_ones() {
        assert_eq!(
            provider_models_from_settings(built_ins(), &[], &Value::Null),
            built_ins()
        );
    }

    #[test]
    fn renames_built_ins_and_appends_the_other_custom_models() {
        let own = json!({ "optionDescriptors": [] });
        let models = provider_models_from_settings(
            built_ins(),
            &[
                json!({ "slug": "old", "name": "Renamed by alias" }),
                json!("other"),
                json!(" mine "),
                json!("mine"),
                json!({ "slug": "named", "name": "Named", "capabilities": own }),
            ],
            &json!({ "shared": true }),
        );
        assert_eq!(
            models,
            [
                json!({ "slug": "new", "name": "Renamed by alias", "aliases": ["old"], "isCustom": false }),
                json!({ "slug": "other", "name": "Other", "isCustom": false }),
                json!({ "slug": "mine", "name": "mine", "isCustom": true, "capabilities": { "shared": true } }),
                json!({ "slug": "named", "name": "Named", "isCustom": true, "capabilities": own }),
            ]
        );
    }

    fn probe(message: Option<&str>) -> ProviderProbeResult {
        ProviderProbeResult {
            installed: true,
            version: Some("1.2.3".to_owned()),
            status: "ready",
            auth: json!({ "status": "unknown" }),
            message: message.map(str::to_owned),
            usage_limits: None,
        }
    }

    #[test]
    fn builds_a_draft_with_only_the_fields_that_are_set() {
        let draft = build_server_provider(BuildServerProviderInput {
            driver: None,
            presentation: ServerProviderPresentation {
                display_name: "Tool",
                show_interaction_mode_toggle: Some(false),
                ..ServerProviderPresentation::default()
            },
            enabled: true,
            checked_at: "2026-01-01T00:00:00.000Z",
            models: Vec::new(),
            slash_commands: vec![compact_slash_command()],
            probe: probe(None),
        });
        assert_eq!(
            Value::Object(draft),
            json!({
                "displayName": "Tool",
                "showInteractionModeToggle": false,
                "enabled": true,
                "installed": true,
                "version": "1.2.3",
                "status": "ready",
                "auth": { "status": "unknown" },
                "setup": { "canAuthenticate": false, "canInstall": false },
                "checkedAt": "2026-01-01T00:00:00.000Z",
                "models": [],
                "slashCommands": [{
                    "name": "compact",
                    "description": "Summarize the conversation and reduce context usage",
                }],
                "skills": [],
            })
        );
    }

    #[test]
    fn reports_a_disabled_provider_and_its_drivers_version_advisory() {
        let draft = build_server_provider(BuildServerProviderInput {
            driver: Some("tool"),
            presentation: ServerProviderPresentation::default(),
            enabled: false,
            checked_at: "2026-01-01T00:00:00.000Z",
            models: Vec::new(),
            slash_commands: Vec::new(),
            probe: probe(Some("Off")),
        });
        assert_eq!(draft["status"], "disabled");
        assert_eq!(draft["message"], "Off");
        assert_eq!(draft["versionAdvisory"]["status"], "unknown");
        assert_eq!(draft["versionAdvisory"]["currentVersion"], "1.2.3");
        assert_eq!(draft["versionAdvisory"]["canUpdate"], false);
    }

    #[test]
    fn trims_text_and_drops_blank_text() {
        assert_eq!(non_empty_trimmed(Some(" a ")).as_deref(), Some("a"));
        assert_eq!(non_empty_trimmed(Some(" \n")), None);
        assert_eq!(non_empty_trimmed(None), None);
    }
}
