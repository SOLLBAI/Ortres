use ortres_provider::provider_core::custom_model_setting::deserialize_custom_models;
use ortres_shared::js_text::js_trim;
use ortres_shared::server_settings::{ServerSettings, resolve_project_provider_instance_enabled};
use ortres_shared::server_settings_pick_override_keys::global_idle_compaction;
use serde_json::Value;

use crate::orchestrator::helpers::text;

/// `CLAUDE_AUTO_COMPACT_WINDOW_PATTERN`.
fn is_auto_compact_window(text: &str) -> bool {
    let digits = text.bytes().all(|byte| byte.is_ascii_digit());
    text.is_empty() || text == "1000000" || (digits && text.len() == 6 && !text.starts_with('0'))
}

/// The `idleCompaction` of a config that `ClaudeSettings` decodes. Another driver's config can
/// decode too.
fn instance_override(config: &Value) -> Option<&str> {
    let config = config.as_object()?;
    let valid = |key: &str, check: fn(&Value) -> bool| config.get(key).is_none_or(check);
    let decodes = valid("enabled", Value::is_boolean)
        && valid("binaryPath", Value::is_string)
        && valid("homePath", Value::is_string)
        && valid("customModels", |models| {
            deserialize_custom_models(models).is_ok()
        })
        && valid("launchArgs", Value::is_string)
        && valid("autoCompactWindow", |window| {
            window
                .as_str()
                .is_some_and(|window| is_auto_compact_window(js_trim(window)))
        });
    let mode = config.get("idleCompaction")?.as_str()?;
    (decodes && matches!(mode, "onReturn" | "beforeCacheExpires" | "off")).then_some(mode)
}

fn instance<'a>(settings: &'a ServerSettings, instance_id: &str) -> Option<&'a Value> {
    settings.get("providerInstances")?.get(instance_id)
}

/// `resolveIdleCompaction`.
pub(super) fn resolve_idle_compaction(settings: &ServerSettings, instance_id: &str) -> String {
    instance(settings, instance_id)
        .and_then(|instance| instance_override(instance.get("config")?))
        .map_or_else(|| global_idle_compaction(settings), str::to_owned)
}

/// Whether `thread` is on an enabled Claude instance that compacts before its cache expires.
pub(super) fn compacts_before_cache_expires(settings: &ServerSettings, thread: &Value) -> bool {
    let instance_id = text(thread, "providerInstanceId").unwrap_or_default();
    let is_claude = match instance(settings, instance_id) {
        Some(instance) => instance["driver"] == "claudeAgent",
        None => instance_id == "claudeAgent",
    };
    is_claude
        && resolve_idle_compaction(settings, instance_id) == "beforeCacheExpires"
        && resolve_project_provider_instance_enabled(
            settings,
            text(thread, "projectId"),
            instance_id,
        )
}
