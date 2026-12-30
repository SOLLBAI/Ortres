//! `resolveSettings`: the settings files of Claude Code, with what an organization manages over
//! them. Checked are the keys that this server reads: another key with a value that Claude Code
//! refuses does not make it skip the file here.

use std::path::{Path, PathBuf};

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::managed::Machine;

pub(super) type Settings = Map<String, Value>;

const RESTRICTIONS: [&str; 5] = [
    "disableBypassPermissionsMode",
    "disableAutoMode",
    "blockReadsOutsideWorkingDirectories",
    "blockWritesOutsideWorkingDirectories",
    "denyInsteadOfPrompting",
];
const RULES: [&str; 4] = ["allow", "ask", "deny", "additionalDirectories"];

/// `String(value)`, which the values of `env` go through.
fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(value) => value.to_string(),
        Value::Number(number) => match number.as_f64() {
            Some(value) if value.fract() == 0.0 && value.abs() < 1e21 => format!("{value:.0}"),
            _ => number.to_string(),
        },
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            let items = items.iter().map(|item| match item {
                Value::Null => String::new(),
                item => js_string(item),
            });
            items.collect::<Vec<_>>().join(",")
        }
        Value::Object(_) => "[object Object]".to_owned(),
    }
}

fn is_text_map(value: &Value) -> bool {
    let entries = value.as_object();
    entries.is_some_and(|entries| entries.values().all(Value::is_string))
}

fn is_text_list(value: &Value) -> bool {
    let items = value.as_array();
    items.is_some_and(|items| items.iter().all(Value::is_string))
}

fn is_cache_lifetime(value: &Value) -> bool {
    value == "5m" || value == "1h"
}

fn write_env_as_text(settings: &mut Settings) {
    if let Some(Value::Object(env)) = settings.get_mut("env") {
        for value in env.values_mut() {
            *value = js_string(value).into();
        }
    }
}

/// Whether Claude Code takes the file of a user or project with these permissions.
fn accepts_permissions(permissions: &Settings) -> bool {
    let switches = ["disableBypassPermissionsMode", "disableAutoMode"];
    let mut set = switches.iter().filter_map(|name| permissions.get(*name));
    let mut rules = RULES.iter().filter_map(|name| permissions.get(*name));
    set.all(|value| value == "disable") && rules.all(Value::is_array)
}

/// The settings of a user or project, `None` when Claude Code skips the whole file.
fn accepted(mut settings: Settings) -> Option<Settings> {
    let is_accepted = settings.iter().all(|(name, value)| match name.as_str() {
        "model" => value.is_string(),
        "env" => value.is_object(),
        "availableModels" => is_text_list(value),
        "modelOverrides" => is_text_map(value),
        "disableAutoMode" => value == "disable",
        "permissions" => value.as_object().is_some_and(accepts_permissions),
        _ => true,
    });
    if !is_accepted {
        return None;
    }
    if let Some(Value::Object(permissions)) = settings.get_mut("permissions") {
        keep_text_rules(permissions);
    }
    settings.retain(|name, value| name != "subagentPromptCacheTtl" || is_cache_lifetime(value));
    write_env_as_text(&mut settings);
    Some(settings)
}

fn keep_text_rules(permissions: &mut Settings) {
    for name in RULES {
        if let Some(Value::Array(rules)) = permissions.get_mut(name) {
            rules.retain(Value::is_string);
        }
    }
}

/// `"disable"` for any value but the two that leave the switch alone.
fn enforce_switch(settings: &mut Settings, name: &str) {
    match settings.get_mut(name) {
        None => {}
        Some(Value::Null | Value::Bool(false)) => {
            settings.shift_remove(name);
        }
        Some(value) => *value = "disable".into(),
    }
}

/// What applies of managed settings: a restriction that cannot be read holds, anything else that
/// cannot be read is left out.
pub(super) fn enforced(mut settings: Settings) -> Settings {
    settings.retain(|name, value| match name.as_str() {
        _ if value.is_null() => false,
        "model" => value.is_string(),
        "env" => value.is_object(),
        "modelOverrides" => is_text_map(value),
        "subagentPromptCacheTtl" => is_cache_lifetime(value),
        _ => true,
    });
    if let Some(models) = settings.get_mut("availableModels") {
        match models {
            Value::Array(models) => models.retain(Value::is_string),
            models => *models = json!([]),
        }
    }
    enforce_switch(&mut settings, "disableAutoMode");
    match settings.get_mut("permissions") {
        None => {}
        Some(Value::Object(permissions)) => {
            enforce_switch(permissions, "disableBypassPermissionsMode");
            enforce_switch(permissions, "disableAutoMode");
            permissions.retain(|name, value| !RULES.contains(&name.as_str()) || value.is_array());
            keep_text_rules(permissions);
            if permissions.is_empty() {
                settings.shift_remove("permissions");
            }
        }
        Some(permissions) => {
            let restrict = |name: &str| match name {
                "disableBypassPermissionsMode" | "disableAutoMode" => json!("disable"),
                _ => json!(true),
            };
            let all = RESTRICTIONS.map(|name| (name.to_owned(), restrict(name)));
            *permissions = Value::Object(Map::from_iter(all));
        }
    }
    write_env_as_text(&mut settings);
    settings
}

/// Lists combine, objects merge by key, and any other value replaces the one before.
fn merge_value(target: &mut Value, value: Value) {
    match (target, value) {
        (Value::Object(target), Value::Object(value)) => merge_keys(target, value, &[]),
        (Value::Array(target), Value::Array(value)) => {
            for item in value {
                if !target.contains(&item) {
                    target.push(item);
                }
            }
        }
        (target, value) => *target = value,
    }
}

fn merge_keys(target: &mut Settings, settings: Settings, whole: &[&str]) {
    for (name, value) in settings {
        match target.get_mut(&name) {
            Some(known) if !whole.contains(&name.as_str()) => merge_value(known, value),
            _ => {
                target.insert(name, value);
            }
        }
    }
}

/// Adds what a file of higher rank says.
pub(super) fn merge(target: &mut Settings, settings: Settings) {
    merge_keys(target, settings, &["fallbackModel", "modelPicker"]);
}

/// Which only the highest managed source sets.
const HIGHEST_ONLY: [&str; 15] = [
    "forceLoginOrgUUID",
    "forceLoginMethod",
    "forceLoginGatewayUrl",
    "gatewayInternalNetworks",
    "apiKeyHelper",
    "awsAuthRefresh",
    "awsCredentialExport",
    "gcpAuthRefresh",
    "otelHeadersHelper",
    "proxyAuthHelper",
    "modelPicker",
    "parentSettingsBehavior",
    "policyHelper",
    "policyHelpers",
    "permissions.defaultMode",
];
/// Which the highest managed source that sets one owns whole.
const WHOLE: [&str; 9] = [
    "fallbackModel",
    "allowedMcpServers",
    "allowedProviders",
    "availableModels",
    "strictKnownMarketplaces",
    "allowedChannelPlugins",
    "modelOverrides",
    "sandbox.credentials.awsPairs",
    "sandbox.ripgrep",
];

/// Whether `true` or `"disable"` holds, whichever source says it.
fn is_restriction(name: &str) -> bool {
    RESTRICTIONS.contains(&name)
        || name.starts_with("disable")
        || (name.starts_with("allowManaged") && name.ends_with("Only"))
}

fn add_below(target: &mut Settings, lower: &Settings, path: &str, is_highest: bool) {
    for (name, value) in lower {
        let path = format!("{path}{name}");
        if !is_highest && HIGHEST_ONLY.contains(&path.as_str()) {
            continue;
        }
        let Some(known) = target.get_mut(name) else {
            // Entry by entry, as a part of it can be for the highest source alone.
            let mut added = value.clone();
            if let (Value::Object(added), Value::Object(value)) = (&mut added, value) {
                added.clear();
                add_below(added, value, &format!("{path}."), is_highest);
            }
            target.insert(name.clone(), added);
            continue;
        };
        if WHOLE.contains(&path.as_str()) || path.starts_with("managedMcpServers.") {
            continue;
        }
        match (known, value) {
            (Value::Object(known), Value::Object(value)) => {
                add_below(known, value, &format!("{path}."), is_highest);
            }
            (Value::Array(known), Value::Array(value)) => {
                for item in value {
                    if !known.contains(item) {
                        known.push(item.clone());
                    }
                }
            }
            (known, value) => {
                if is_restriction(name) && (*value == true || value == "disable") {
                    *known = value.clone();
                }
            }
        }
    }
}

/// Adds what a managed source of lower rank says, where the sources are combined.
pub(super) fn merge_below(target: &mut Settings, lower: &Settings, is_highest: bool) {
    add_below(target, lower, "", is_highest);
}

fn read_file(path: &Path) -> Option<Settings> {
    let text = std::fs::read_to_string(path).ok()?;
    let settings = serde_json::from_str(text.trim_start_matches('\u{FEFF}')).ok()?;
    accepted(settings)
}

pub(super) fn resolve(
    config_dir: &Path,
    options: &Value,
    machine: Machine,
) -> Result<Value, String> {
    let cwd = match options["cwd"].as_str() {
        Some(cwd) => PathBuf::from(cwd),
        None => std::env::current_dir().map_err(|error| error.to_string())?,
    };
    let project = cwd.join(".claude");
    let asked = options["settingSources"].as_array();
    let is_asked = |source: &str| asked.is_some_and(|asked| asked.iter().any(|it| it == source));
    let files = [
        ("user", config_dir.join("settings.json")),
        ("project", project.join("settings.json")),
        ("local", project.join("settings.local.json")),
    ];
    let mut effective = Settings::new();
    let mut sources = Vec::new();
    for (source, path) in files {
        let settings = is_asked(source).then(|| read_file(&path)).flatten();
        let Some(settings) = settings.filter(|settings| !settings.is_empty()) else {
            continue;
        };
        sources.push(json!({ "source": source, "settings": settings }));
        merge(&mut effective, settings);
    }
    let remote = options["serverManagedSettings"].as_object().cloned();
    if let Some(managed) = machine.policy(remote) {
        sources.push(json!({ "source": "managed", "settings": managed }));
        let whole = ["fallbackModel", "modelPicker", "availableModels"];
        merge_keys(&mut effective, managed, &whole);
    }
    Ok(json!({ "effective": effective, "sources": sources }))
}

/// Whether nothing but white space is in the text.
pub(super) fn is_blank(text: &str) -> bool {
    js_trim(text).is_empty()
}
