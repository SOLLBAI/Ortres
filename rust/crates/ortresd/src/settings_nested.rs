#![allow(dead_code)]
//! The lists, records and nested objects of `settings.json` for `server.getSettings`,
//! ported from `packages/contracts/src/settings.ts`, `usage.ts`, `baseSchemas.ts` and `speech.ts`.

use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::settings_plain::{
    js_trim, json_int, json_number, provider_instance_id, trimmed_non_empty, trimmed_string,
    utf16_len,
};

const KEEP_WHEN: &[&str] = &["any-local-files", "uncommitted-changes", "tracked-changes"];
const IDLE_COMPACTION_MODES: &[&str] = &["onReturn", "beforeCacheExpires", "off"];
const SNOOZE_DAYS: &[&str] = &[
    "today",
    "tomorrow",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];
const BACKGROUND_PROFILES: &[&str] = &["balanced", "performance", "battery-saver"];
const BACKGROUND_PROFILE_SELECTIONS: &[&str] =
    &["balanced", "performance", "battery-saver", "custom"];
const WRITING_STYLE_MODES: &[&str] = &["repo_conventions", "conventional_commits", "custom"];

fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

fn value_object(entries: Vec<(&str, Value)>) -> Value {
    let mut map = Map::new();
    for (key, value) in entries {
        map.insert(key.to_owned(), value);
    }
    Value::Object(map)
}

fn literal_value(value: &Value, allowed: &[&str]) -> Option<Value> {
    let value = value.as_str()?;
    allowed.contains(&value).then(|| text(value))
}

fn value_or_default(
    value: Option<&Value>,
    default: Value,
    decode: fn(&Value) -> Option<Value>,
) -> Option<Value> {
    match value {
        Some(value) => decode(value),
        None => Some(default),
    }
}

fn string_array(value: &Value) -> Option<Vec<String>> {
    let items = value.as_array()?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        out.push(item.as_str()?.to_owned());
    }
    Some(out)
}

fn values_from_strings(values: Vec<String>) -> Value {
    Value::Array(values.into_iter().map(Value::String).collect())
}

fn nullable_int_range(value: &Value, minimum: i64, maximum: i64) -> Option<Value> {
    match value {
        Value::Null => Some(Value::Null),
        _ => {
            let number = json_int(value)?;
            (minimum..=maximum)
                .contains(&number)
                .then(|| Value::from(number))
        }
    }
}

fn non_negative_number(value: &Value) -> Option<Value> {
    let normalized = json_number(value)?;
    let number = normalized.as_f64()?;
    (number >= 0.0).then_some(normalized)
}

fn record<K, F>(value: &Value, key: K, mut entry: F) -> Option<Map<String, Value>>
where
    K: Fn(&str) -> Option<String>,
    F: FnMut(&Value) -> Option<Value>,
{
    let object = value.as_object()?;
    let mut out = Map::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (raw_key, raw_value) in object {
        let decoded_key = key(raw_key)?;
        if !decoded_key.is_empty() && decoded_key.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        if !seen.insert(decoded_key.clone()) {
            return None;
        }
        let decoded_value = entry(raw_value)?;
        out.insert(decoded_key, decoded_value);
    }
    Some(out)
}

fn decode_favorites(value: &Value) -> Option<Value> {
    match value {
        Value::Null => Some(Value::Null),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let object = item.as_object()?;
                let provider = provider_instance_id(object.get("provider")?)?;
                let model = trimmed_non_empty(object.get("model")?)?;
                out.push(value_object(vec![
                    ("provider", text(&provider)),
                    ("model", text(&model)),
                ]));
            }
            Some(Value::Array(out))
        }
        _ => None,
    }
}

fn decode_provider_model_preferences(value: &Value) -> Option<Value> {
    match value {
        Value::Null => Some(Value::Null),
        Value::Object(_) => {
            let map = record(
                value,
                |key| provider_instance_id(&text(key)),
                |entry| {
                    let object = entry.as_object()?;
                    let hidden_models = match object.get("hiddenModels") {
                        None => Vec::new(),
                        Some(value) => string_array(value)?,
                    };
                    let model_order = match object.get("modelOrder") {
                        None => Vec::new(),
                        Some(value) => string_array(value)?,
                    };
                    Some(value_object(vec![
                        ("hiddenModels", values_from_strings(hidden_models)),
                        ("modelOrder", values_from_strings(model_order)),
                    ]))
                },
            )?;
            Some(Value::Object(map))
        }
        _ => None,
    }
}

fn decode_model_usage(value: &Value) -> Option<Value> {
    let items = value.as_array()?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let object = item.as_object()?;
        let provider = provider_instance_id(object.get("provider")?)?;
        let model = trimmed_non_empty(object.get("model")?)?;
        let count = json_int(object.get("count")?)?;
        if count <= 0 {
            return None;
        }
        let last_used_at = json_number(object.get("lastUsedAt")?)?;
        out.push(value_object(vec![
            ("provider", text(&provider)),
            ("model", text(&model)),
            ("count", Value::from(count)),
            ("lastUsedAt", last_used_at),
        ]));
    }
    Some(Value::Array(out))
}

fn decode_worktree_cleanup_rules(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let keep_when = match object.get("worktreeKeepWhen") {
        None => text("uncommitted-changes"),
        Some(value) => literal_value(value, KEEP_WHEN)?,
    };
    let after_days = nullable_int_range(object.get("worktreeAfterDays")?, 1, 3650)?;
    let settled_after_days = match object.get("worktreeSettledAfterDays") {
        None => Value::Null,
        Some(value) => nullable_int_range(value, 0, 3650)?,
    };
    let on_merge = object.get("worktreeOnMerge")?.as_bool()?;
    let on_delete = object.get("worktreeOnDelete")?.as_bool()?;
    let unchanged = object.get("worktreeUnchanged")?.as_bool()?;
    Some(value_object(vec![
        ("worktreeKeepWhen", keep_when),
        ("worktreeAfterDays", after_days),
        ("worktreeSettledAfterDays", settled_after_days),
        ("worktreeOnMerge", Value::Bool(on_merge)),
        ("worktreeOnDelete", Value::Bool(on_delete)),
        ("worktreeUnchanged", Value::Bool(unchanged)),
    ]))
}

fn decode_worktree_cleanup(value: &Value) -> Option<Value> {
    match value {
        Value::Null => Some(Value::Null),
        Value::Object(object) => {
            let mode = object.get("mode")?.as_str()?;
            match mode {
                "off" => Some(value_object(vec![("mode", text("off"))])),
                "custom" => {
                    let rules = decode_worktree_cleanup_rules(object.get("rules")?)?;
                    Some(value_object(vec![
                        ("mode", text("custom")),
                        ("rules", rules),
                    ]))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn decode_storage_cleanup(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let keep_when = match object.get("worktreeKeepWhen") {
        None => text("uncommitted-changes"),
        Some(value) => literal_value(value, KEEP_WHEN)?,
    };
    let after_days = match object.get("worktreeAfterDays") {
        None => Value::Null,
        Some(value) => nullable_int_range(value, 1, 3650)?,
    };
    let settled_after_days = match object.get("worktreeSettledAfterDays") {
        None => Value::Null,
        Some(value) => nullable_int_range(value, 0, 3650)?,
    };
    let boolean_or_false = |key: &str| -> Option<bool> {
        match object.get(key) {
            None => Some(false),
            Some(value) => value.as_bool(),
        }
    };
    let browser_artifacts_after_days = match object.get("browserArtifactsAfterDays") {
        None => Value::Null,
        Some(value) => nullable_int_range(value, 1, 3650)?,
    };
    let logs_after_days = match object.get("logsAfterDays") {
        None => Value::Null,
        Some(value) => nullable_int_range(value, 1, 3650)?,
    };
    Some(value_object(vec![
        ("worktreeKeepWhen", keep_when),
        ("worktreeAfterDays", after_days),
        ("worktreeSettledAfterDays", settled_after_days),
        (
            "worktreeOnMerge",
            Value::Bool(boolean_or_false("worktreeOnMerge")?),
        ),
        (
            "worktreeOnDelete",
            Value::Bool(boolean_or_false("worktreeOnDelete")?),
        ),
        (
            "worktreeUnchanged",
            Value::Bool(boolean_or_false("worktreeUnchanged")?),
        ),
        ("browserArtifactsAfterDays", browser_artifacts_after_days),
        ("logsAfterDays", logs_after_days),
    ]))
}

fn decode_previous_worktrees_directories(value: &Value) -> Option<Value> {
    let items = value.as_array()?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        out.push(Value::String(trimmed_string(item)?));
    }
    Some(Value::Array(out))
}

fn decode_speech_project_custom_words(value: &Value) -> Option<Value> {
    match value {
        Value::Array(items) if items.is_empty() => Some(Value::Array(Vec::new())),
        _ => None,
    }
}

fn decode_project_bool_record(value: &Value) -> Option<Value> {
    let map = record(
        value,
        |key| trimmed_non_empty(&text(key)),
        |entry| entry.as_bool().map(Value::Bool),
    )?;
    Some(Value::Object(map))
}

fn decode_compact_idle_threads(value: &Value) -> Option<Value> {
    match value {
        Value::Bool(flag) => Some(Value::Bool(*flag)),
        Value::String(mode) if IDLE_COMPACTION_MODES.contains(&mode.as_str()) => {
            Some(Value::String(mode.clone()))
        }
        _ => None,
    }
}

fn valid_snooze_time(time: &str) -> bool {
    if utf16_len(time) != 5 {
        return false;
    }
    let bytes = time.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return false;
    }
    if !bytes[0].is_ascii_digit()
        || !bytes[1].is_ascii_digit()
        || !bytes[3].is_ascii_digit()
        || !bytes[4].is_ascii_digit()
    {
        return false;
    }
    let hour = (bytes[0] - b'0') * 10 + (bytes[1] - b'0');
    let minute = (bytes[3] - b'0') * 10 + (bytes[4] - b'0');
    hour <= 23 && minute <= 59
}

fn default_snooze_presets() -> Value {
    Value::Array(vec![
        value_object(vec![("kind", text("after")), ("minutes", Value::from(60))]),
        value_object(vec![("kind", text("after")), ("minutes", Value::from(180))]),
        value_object(vec![
            ("kind", text("at")),
            ("day", text("today")),
            ("time", text("18:00")),
        ]),
        value_object(vec![
            ("kind", text("at")),
            ("day", text("tomorrow")),
            ("time", text("09:00")),
        ]),
        value_object(vec![
            ("kind", text("at")),
            ("day", text("monday")),
            ("time", text("09:00")),
        ]),
    ])
}

fn decode_snooze_presets(value: &Value) -> Option<Value> {
    let items = value.as_array()?;
    if items.len() > 8 {
        return None;
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let object = item.as_object()?;
        let kind = object.get("kind")?.as_str()?;
        match kind {
            "after" => {
                let minutes = json_int(object.get("minutes")?)?;
                if !(1..=43_200).contains(&minutes) {
                    return None;
                }
                out.push(value_object(vec![
                    ("kind", text("after")),
                    ("minutes", Value::from(minutes)),
                ]));
            }
            "at" => {
                let day = literal_value(object.get("day")?, SNOOZE_DAYS)?;
                let time = object.get("time")?.as_str()?;
                if !valid_snooze_time(time) {
                    return None;
                }
                out.push(value_object(vec![
                    ("kind", text("at")),
                    ("day", day),
                    ("time", text(time)),
                ]));
            }
            _ => return None,
        }
    }
    Some(Value::Array(out))
}

fn decode_hidden_thread_tags(value: &Value) -> Option<Value> {
    let items = value.as_array()?;
    let tags = items
        .iter()
        .filter_map(|item| item.as_str().map(|tag| Value::String(tag.to_owned())))
        .collect();
    Some(Value::Array(tags))
}

fn decode_background_activity_overrides(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let mut out = Map::new();
    for key in [
        "automaticGitFetchInterval",
        "providerHealthRefreshInterval",
        "hostPowerMonitorActiveInterval",
        "hostPowerMonitorIdleInterval",
    ] {
        if let Some(entry) = object.get(key) {
            out.insert(key.to_owned(), json_number(entry)?);
        }
    }
    for key in [
        "pauseWhenHostLocked",
        "pauseWhenHostLowPower",
        "pauseWhenClientLowPower",
        "pauseWhenOnBattery",
    ] {
        if let Some(entry) = object.get(key) {
            out.insert(key.to_owned(), Value::Bool(entry.as_bool()?));
        }
    }
    Some(Value::Object(out))
}

fn decode_background_activity(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let schema_version = match object.get("schemaVersion") {
        None => 1,
        Some(value) => {
            if json_int(value)? != 1 {
                return None;
            }
            1
        }
    };
    let profile = match object.get("profile") {
        None => text("balanced"),
        Some(value) => literal_value(value, BACKGROUND_PROFILE_SELECTIONS)?,
    };
    let base_profile = match object.get("baseProfile") {
        None => None,
        Some(value) => Some(literal_value(value, BACKGROUND_PROFILES)?),
    };
    let overrides = match object.get("overrides") {
        None => Value::Object(Map::new()),
        Some(value) => decode_background_activity_overrides(value)?,
    };
    let mut fields = vec![
        ("schemaVersion", Value::from(schema_version)),
        ("profile", profile),
    ];
    if let Some(base_profile) = base_profile {
        fields.push(("baseProfile", base_profile));
    }
    fields.push(("overrides", overrides));
    Some(value_object(fields))
}

fn decode_source_control_writing_style(value: &Value) -> Option<Value> {
    match value {
        Value::String(legacy) => {
            let instructions = js_trim(legacy);
            let mode = if instructions.is_empty() {
                "repo_conventions"
            } else {
                "custom"
            };
            Some(value_object(vec![
                ("mode", text(mode)),
                ("customInstructions", text(instructions)),
                ("followChangeRequestTemplates", Value::Bool(true)),
            ]))
        }
        Value::Object(object) => {
            let mode = match object.get("mode") {
                None => text("repo_conventions"),
                Some(value) => literal_value(value, WRITING_STYLE_MODES)?,
            };
            let custom_instructions = match object.get("customInstructions") {
                None => text(""),
                Some(value) => Value::String(trimmed_string(value)?),
            };
            let follow = match object.get("followChangeRequestTemplates") {
                None => true,
                Some(value) => value.as_bool()?,
            };
            Some(value_object(vec![
                ("mode", mode),
                ("customInstructions", custom_instructions),
                ("followChangeRequestTemplates", Value::Bool(follow)),
            ]))
        }
        _ => None,
    }
}

fn decode_source_control_authorized_repositories(value: &Value) -> Option<Value> {
    let map = record(
        value,
        |key| Some(key.to_owned()),
        |entry| {
            let items = entry.as_array()?;
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(Value::String(trimmed_string(item)?));
            }
            Some(Value::Array(out))
        },
    )?;
    Some(Value::Object(map))
}

fn decode_offered_source_control_providers(value: &Value) -> Option<Value> {
    let map = record(
        value,
        |key| Some(key.to_owned()),
        |entry| entry.as_bool().map(Value::Bool),
    )?;
    Some(Value::Object(map))
}

fn decode_usage_price_overrides(value: &Value) -> Option<Value> {
    let map = record(
        value,
        |key| trimmed_non_empty(&text(key)),
        |entry| {
            let object = entry.as_object()?;
            let mut fields = vec![
                (
                    "inputCostPerMillionTokens",
                    non_negative_number(object.get("inputCostPerMillionTokens")?)?,
                ),
                (
                    "outputCostPerMillionTokens",
                    non_negative_number(object.get("outputCostPerMillionTokens")?)?,
                ),
            ];
            if let Some(value) = object.get("cacheReadCostPerMillionTokens") {
                fields.push(("cacheReadCostPerMillionTokens", non_negative_number(value)?));
            }
            if let Some(value) = object.get("cacheWriteCostPerMillionTokens") {
                fields.push((
                    "cacheWriteCostPerMillionTokens",
                    non_negative_number(value)?,
                ));
            }
            Some(value_object(fields))
        },
    )?;
    Some(Value::Object(map))
}

fn decode_usage_model_aliases(value: &Value) -> Option<Value> {
    let map = record(
        value,
        |key| trimmed_non_empty(&text(key)),
        |entry| trimmed_non_empty(entry).map(Value::String),
    )?;
    Some(Value::Object(map))
}

fn decode_usage_model_filter(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let mut out = Map::new();
    for key in ["include", "exclude"] {
        if let Some(entries) = object.get(key) {
            let items = entries.as_array()?;
            let mut selectors = Vec::with_capacity(items.len());
            for item in items {
                let selector = item.as_object()?;
                let model = trimmed_non_empty(selector.get("model")?)?;
                let mut fields: Vec<(&str, Value)> = Vec::new();
                if let Some(provider) = selector.get("provider") {
                    fields.push(("provider", Value::String(trimmed_non_empty(provider)?)));
                }
                fields.push(("model", Value::String(model)));
                selectors.push(value_object(fields));
            }
            out.insert(key.to_owned(), Value::Array(selectors));
        }
    }
    Some(Value::Object(out))
}

/// The nested fields of `PersistedServerSettings`, decoded and encoded for the wire, in the order of
/// `ServerSettings`. `idleCompaction` and `usageModelFilter` are in the list only when they have a value.
pub fn decode_nested_fields(file: &Map<String, Value>) -> Option<Vec<(&'static str, Value)>> {
    let mut out: Vec<(&'static str, Value)> = Vec::with_capacity(26);
    let empty_object = Value::Object(Map::new());

    out.push((
        "favorites",
        value_or_default(file.get("favorites"), Value::Null, decode_favorites)?,
    ));
    out.push((
        "providerModelPreferences",
        value_or_default(
            file.get("providerModelPreferences"),
            Value::Null,
            decode_provider_model_preferences,
        )?,
    ));
    out.push((
        "modelUsage",
        value_or_default(
            file.get("modelUsage"),
            Value::Array(Vec::new()),
            decode_model_usage,
        )?,
    ));
    out.push((
        "worktreeCleanup",
        value_or_default(
            file.get("worktreeCleanup"),
            Value::Null,
            decode_worktree_cleanup,
        )?,
    ));
    let storage_cleanup = decode_storage_cleanup(match file.get("storageCleanup") {
        Some(value) => value,
        None => &empty_object,
    })?;
    out.push(("storageCleanup", storage_cleanup));
    out.push((
        "previousWorktreesDirectories",
        value_or_default(
            file.get("previousWorktreesDirectories"),
            Value::Array(Vec::new()),
            decode_previous_worktrees_directories,
        )?,
    ));
    out.push((
        "speechProjectCustomWords",
        value_or_default(
            file.get("speechProjectCustomWords"),
            Value::Array(Vec::new()),
            decode_speech_project_custom_words,
        )?,
    ));
    out.push((
        "projectAgentBrowserAccessOverrides",
        value_or_default(
            file.get("projectAgentBrowserAccessOverrides"),
            Value::Object(Map::new()),
            decode_project_bool_record,
        )?,
    ));
    out.push((
        "projectAutoPullOverrides",
        value_or_default(
            file.get("projectAutoPullOverrides"),
            Value::Object(Map::new()),
            decode_project_bool_record,
        )?,
    ));
    out.push((
        "compactIdleThreads",
        value_or_default(
            file.get("compactIdleThreads"),
            Value::Bool(false),
            decode_compact_idle_threads,
        )?,
    ));
    if let Some(value) = file.get("idleCompaction") {
        let mode = value.as_str()?;
        if !IDLE_COMPACTION_MODES.contains(&mode) {
            return None;
        }
        out.push(("idleCompaction", Value::String(mode.to_owned())));
    }
    out.push((
        "snoozePresets",
        value_or_default(
            file.get("snoozePresets"),
            default_snooze_presets(),
            decode_snooze_presets,
        )?,
    ));
    out.push((
        "hiddenThreadTags",
        value_or_default(
            file.get("hiddenThreadTags"),
            Value::Array(Vec::new()),
            decode_hidden_thread_tags,
        )?,
    ));
    let background_activity = decode_background_activity(match file.get("backgroundActivity") {
        Some(value) => value,
        None => &empty_object,
    })?;
    out.push(("backgroundActivity", background_activity));
    let writing_style =
        decode_source_control_writing_style(match file.get("sourceControlWritingStyle") {
            Some(value) => value,
            None => &empty_object,
        })?;
    out.push(("sourceControlWritingStyle", writing_style));
    out.push((
        "sourceControlAuthorizedRepositories",
        value_or_default(
            file.get("sourceControlAuthorizedRepositories"),
            Value::Object(Map::new()),
            decode_source_control_authorized_repositories,
        )?,
    ));
    out.push((
        "offeredSourceControlProviders",
        value_or_default(
            file.get("offeredSourceControlProviders"),
            Value::Object(Map::new()),
            decode_offered_source_control_providers,
        )?,
    ));
    out.push((
        "usagePriceOverrides",
        value_or_default(
            file.get("usagePriceOverrides"),
            Value::Object(Map::new()),
            decode_usage_price_overrides,
        )?,
    ));
    out.push((
        "usageModelAliases",
        value_or_default(
            file.get("usageModelAliases"),
            Value::Object(Map::new()),
            decode_usage_model_aliases,
        )?,
    ));
    if let Some(raw) = file.get("usageModelFilter")
        && let Some(decoded) = decode_usage_model_filter(raw)
    {
        out.push(("usageModelFilter", decoded));
    }

    Some(out)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn decode(file: Value) -> Option<String> {
        let map = file.as_object().unwrap();
        let fields = decode_nested_fields(map)?;
        let mut out = Map::new();
        for (key, value) in fields {
            out.insert(key.to_owned(), value);
        }
        Some(serde_json::to_string(&Value::Object(out)).unwrap())
    }

    fn decoded_field(file: Value, field: &str) -> Option<String> {
        let map = file.as_object().unwrap();
        let fields = decode_nested_fields(map)?;
        fields
            .into_iter()
            .find(|(key, _)| *key == field)
            .map(|(_, value)| serde_json::to_string(&value).unwrap())
    }

    const DEFAULTS: &str = r#"{"favorites":null,"providerModelPreferences":null,"modelUsage":[],"worktreeCleanup":null,"storageCleanup":{"worktreeKeepWhen":"uncommitted-changes","worktreeAfterDays":null,"worktreeSettledAfterDays":null,"worktreeOnMerge":false,"worktreeOnDelete":false,"worktreeUnchanged":false,"browserArtifactsAfterDays":null,"logsAfterDays":null},"previousWorktreesDirectories":[],"speechProjectCustomWords":[],"projectAgentBrowserAccessOverrides":{},"projectAutoPullOverrides":{},"compactIdleThreads":false,"snoozePresets":[{"kind":"after","minutes":60},{"kind":"after","minutes":180},{"kind":"at","day":"today","time":"18:00"},{"kind":"at","day":"tomorrow","time":"09:00"},{"kind":"at","day":"monday","time":"09:00"}],"hiddenThreadTags":[],"backgroundActivity":{"schemaVersion":1,"profile":"balanced","overrides":{}},"sourceControlWritingStyle":{"mode":"repo_conventions","customInstructions":"","followChangeRequestTemplates":true},"sourceControlAuthorizedRepositories":{},"offeredSourceControlProviders":{},"usagePriceOverrides":{},"usageModelAliases":{}}"#;

    #[test]
    fn fills_every_nested_default() {
        assert_eq!(decode(json!({})).as_deref(), Some(DEFAULTS));
    }

    #[test]
    fn decodes_present_nested_values_in_contract_order() {
        let expected = r#"{"favorites":[{"provider":"codex","model":"gpt-5"}],"providerModelPreferences":{"codex":{"hiddenModels":[],"modelOrder":[]},"claudeAgent":{"hiddenModels":[" a "],"modelOrder":["b"]}},"modelUsage":[{"provider":"codex","model":"m","count":2,"lastUsedAt":1767225600000}],"worktreeCleanup":{"mode":"custom","rules":{"worktreeKeepWhen":"uncommitted-changes","worktreeAfterDays":3,"worktreeSettledAfterDays":null,"worktreeOnMerge":true,"worktreeOnDelete":false,"worktreeUnchanged":false}},"storageCleanup":{"worktreeKeepWhen":"tracked-changes","worktreeAfterDays":null,"worktreeSettledAfterDays":null,"worktreeOnMerge":false,"worktreeOnDelete":false,"worktreeUnchanged":false,"browserArtifactsAfterDays":null,"logsAfterDays":30},"previousWorktreesDirectories":["/a",""],"speechProjectCustomWords":[],"projectAgentBrowserAccessOverrides":{"p1":true},"projectAutoPullOverrides":{"p2":false},"compactIdleThreads":"onReturn","idleCompaction":"beforeCacheExpires","snoozePresets":[{"kind":"after","minutes":5},{"kind":"at","day":"friday","time":"23:59"}],"hiddenThreadTags":["a"," b "],"backgroundActivity":{"schemaVersion":1,"profile":"custom","baseProfile":"performance","overrides":{"automaticGitFetchInterval":60000,"pauseWhenOnBattery":true}},"sourceControlWritingStyle":{"mode":"custom","customInstructions":"use emoji","followChangeRequestTemplates":true},"sourceControlAuthorizedRepositories":{"github.com":["o/r"]},"offeredSourceControlProviders":{"gitlab":true},"usagePriceOverrides":{"m":{"inputCostPerMillionTokens":1,"outputCostPerMillionTokens":2.5,"cacheReadCostPerMillionTokens":0}},"usageModelAliases":{"a":"b"},"usageModelFilter":{"include":[{"model":"m"}],"exclude":[{"provider":"codex","model":"x"}]}}"#;
        let file = json!({
            "favorites":[{"provider":" codex ","model":" gpt-5 ","note":1}],
            "providerModelPreferences":{"codex":{},"claudeAgent":{"hiddenModels":[" a "],"modelOrder":["b"],"z":1}},
            "modelUsage":[{"provider":"codex","model":"m","count":2,"lastUsedAt":1767225600000_i64}],
            "worktreeCleanup":{"mode":"custom","rules":{"worktreeAfterDays":3,"worktreeOnMerge":true,"worktreeOnDelete":false,"worktreeUnchanged":false}},
            "storageCleanup":{"logsAfterDays":30,"worktreeKeepWhen":"tracked-changes"},
            "previousWorktreesDirectories":[" /a ",""],
            "speechProjectCustomWords":[],
            "projectAgentBrowserAccessOverrides":{" p1 ":true},
            "projectAutoPullOverrides":{"p2":false},
            "compactIdleThreads":"onReturn",
            "idleCompaction":"beforeCacheExpires",
            "snoozePresets":[{"kind":"after","minutes":5,"x":1},{"kind":"at","day":"friday","time":"23:59"}],
            "hiddenThreadTags":["a",1,null," b "],
            "backgroundActivity":{"profile":"custom","baseProfile":"performance","overrides":{"pauseWhenOnBattery":true,"automaticGitFetchInterval":60000},"x":1},
            "sourceControlWritingStyle":" use emoji ",
            "sourceControlAuthorizedRepositories":{"github.com":[" o/r "]},
            "offeredSourceControlProviders":{"gitlab":true},
            "usagePriceOverrides":{" m ":{"outputCostPerMillionTokens":2.5,"inputCostPerMillionTokens":1,"cacheReadCostPerMillionTokens":0}},
            "usageModelAliases":{" a ":" b "},
            "usageModelFilter":{"exclude":[{"model":"x","provider":" codex "}],"include":[{"model":" m "}]}
        });
        assert_eq!(decode(file).as_deref(), Some(expected));
    }

    #[test]
    fn single_field_outputs() {
        let cases = [
            (
                json!({"worktreeCleanup":{"mode":"off","rules":5}}),
                "worktreeCleanup",
                r#"{"mode":"off"}"#,
            ),
            (
                json!({"backgroundActivity":{"overrides":{"hostPowerMonitorIdleInterval":5,"pauseWhenHostLocked":false,"bogus":1}}}),
                "backgroundActivity",
                r#"{"schemaVersion":1,"profile":"balanced","overrides":{"hostPowerMonitorIdleInterval":5,"pauseWhenHostLocked":false}}"#,
            ),
            (
                json!({"sourceControlWritingStyle":""}),
                "sourceControlWritingStyle",
                r#"{"mode":"repo_conventions","customInstructions":"","followChangeRequestTemplates":true}"#,
            ),
            (
                json!({"sourceControlWritingStyle":{"customInstructions":" x ","followChangeRequestTemplates":false,"x":1}}),
                "sourceControlWritingStyle",
                r#"{"mode":"repo_conventions","customInstructions":"x","followChangeRequestTemplates":false}"#,
            ),
            (
                json!({"sourceControlAuthorizedRepositories":{" h ":[]}}),
                "sourceControlAuthorizedRepositories",
                r#"{" h ":[]}"#,
            ),
            (
                json!({"snoozePresets":[{"kind":"after","minutes":1.0}]}),
                "snoozePresets",
                r#"[{"kind":"after","minutes":1}]"#,
            ),
            (
                json!({"usagePriceOverrides":{"m":{"inputCostPerMillionTokens":0.15,"outputCostPerMillionTokens":0.6,"cacheWriteCostPerMillionTokens":0.1875}}}),
                "usagePriceOverrides",
                r#"{"m":{"inputCostPerMillionTokens":0.15,"outputCostPerMillionTokens":0.6,"cacheWriteCostPerMillionTokens":0.1875}}"#,
            ),
            (json!({"usageModelFilter":{}}), "usageModelFilter", "{}"),
        ];
        for (file, field, expected) in cases {
            assert_eq!(
                decoded_field(file, field).as_deref(),
                Some(expected),
                "{field}"
            );
        }
    }

    #[test]
    fn usage_model_filter_is_left_out_when_any_part_fails() {
        let cases = [
            json!({"usageModelFilter":{"include":[{"model":""}]}}),
            json!({"usageModelFilter":{"include":[{"provider":"","model":"m"}]}}),
            json!({"usageModelFilter":{"include":null}}),
            json!({"usageModelFilter":"bad"}),
        ];
        for file in cases {
            let label = file.to_string();
            assert_eq!(decode(file).as_deref(), Some(DEFAULTS), "{label}");
        }
    }

    #[test]
    fn rejects_files_node_rejects() {
        let cases = [
            json!({"favorites":[{"provider":"1codex","model":"m"}]}),
            json!({"providerModelPreferences":{"bad key":{}}}),
            json!({"providerModelPreferences":{"codex":{"hiddenModels":null}}}),
            json!({"modelUsage":[{"provider":"codex","model":"m","count":0,"lastUsedAt":1}]}),
            json!({"worktreeCleanup":{"mode":"custom","rules":{"worktreeOnMerge":true,"worktreeOnDelete":false,"worktreeUnchanged":false}}}),
            json!({"storageCleanup":{"logsAfterDays":0}}),
            json!({"previousWorktreesDirectories":null}),
            json!({"projectAutoPullOverrides":{"":true}}),
            json!({"projectAutoPullOverrides":{"p":1}}),
            json!({"idleCompaction":"bad"}),
            json!({"idleCompaction":null}),
            json!({"snoozePresets":[{"kind":"at","day":"friday","time":"24:00"}]}),
            json!({"snoozePresets":[{"kind":"after","minutes":43201}]}),
            json!({"snoozePresets":[{"kind":"at","day":"friday","time":"09:00\n"}]}),
            json!({"snoozePresets":[{"kind":"after","minutes":1},{"kind":"after","minutes":1},{"kind":"after","minutes":1},{"kind":"after","minutes":1},{"kind":"after","minutes":1},{"kind":"after","minutes":1},{"kind":"after","minutes":1},{"kind":"after","minutes":1},{"kind":"after","minutes":1}]}),
            json!({"hiddenThreadTags":"a"}),
            json!({"backgroundActivity":{"schemaVersion":2}}),
            json!({"backgroundActivity":null}),
            json!({"backgroundActivity":{"baseProfile":"custom"}}),
            json!({"sourceControlWritingStyle":{"mode":"bad"}}),
            json!({"sourceControlWritingStyle":5}),
            json!({"usagePriceOverrides":{"m":{"inputCostPerMillionTokens":-1,"outputCostPerMillionTokens":2}}}),
            json!({"usageModelAliases":{" ":"b"}}),
            json!({"speechProjectCustomWords":[{"term":"A","aliases":["a"]}]}),
        ];
        for file in cases {
            let label = file.to_string();
            assert_eq!(decode(file), None, "{label}");
        }
    }

    #[test]
    fn rejects_values_node_decodes_but_this_port_cannot_promise() {
        let cases = [
            json!({"projectAutoPullOverrides":{"a":true," a":false}}),
            json!({"usageModelAliases":{"b":"x","10":"y","2":"z"}}),
            json!({"speechProjectCustomWords":[{"term":"Ortres","aliases":["or tres"]}]}),
        ];
        for file in cases {
            let label = file.to_string();
            assert_eq!(decode(file), None, "{label}");
        }
    }
}
