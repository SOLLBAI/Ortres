#![allow(dead_code)]

//! Port of `packages/shared/src/managedPolicyFile.ts` lines 337–603 (part 2 of 2).
//!
//! Declarations: `run`, `decodeJsonExit`, `PolicyRegistryValue`, `setPath`,
//! `dwordBoolean`, `windowsPolicyDocument`, `decodeForcedExit`,
//! `withoutProfileKeys`, `unwrapForced`, `readPlatformPolicy`, `readManagedPolicy`.
//! Part 1 (`mod.rs`, #2114) is not merged on `origin/main` yet (blocker
//! analysis #3497), so the part-1 types this slice reads (`ManagedPolicyFileError`,
//! `ManagedPolicyDocument`, `RegistryValue`/`RegistryKey`, policy tables, paths)
//! are modelled locally below with exact JSON field names.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `CommandOutput` (`run` return).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub stdout: String,
    pub exit_code: i64,
}

/// `ChildProcessSpawner.spawn` equivalent: runs a command, returns stdout + exit code.
pub type SpawnFn = Arc<
    dyn Fn(
            String,
            Vec<String>,
        ) -> Pin<Box<dyn Future<Output = Result<CommandOutput, String>> + Send>>
        + Send
        + Sync,
>;

/// `run`: spawn ignoring stdin/stderr, collect stdout and exit code, 10s timeout.
pub async fn run(
    spawn: &SpawnFn,
    command: &str,
    args: &[&str],
    timeout: std::time::Duration,
) -> Result<CommandOutput, String> {
    let owned_args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
    match tokio::time::timeout(timeout, spawn(command.to_string(), owned_args)).await {
        Ok(result) => result,
        Err(_) => Err("timeout".to_string()),
    }
}

/// `decodeJsonExit` (`Schema.decodeUnknownExit(fromJsonString(Unknown))`).
pub fn decode_json_exit(json: &str) -> Result<Value, String> {
    serde_json::from_str(json).map_err(|e| e.to_string())
}

/// `ManagedPolicyFileError` (part 1, lines 20–33).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedPolicyFileError {
    pub path: String,
    pub reason: String,
    pub cause: Option<String>,
}

impl ManagedPolicyFileError {
    pub fn new(path: &str, reason: impl Into<String>) -> Self {
        Self {
            path: path.to_string(),
            reason: reason.into(),
            cause: None,
        }
    }

    pub fn with_cause(path: &str, reason: impl Into<String>, cause: impl Into<String>) -> Self {
        Self {
            path: path.to_string(),
            reason: reason.into(),
            cause: Some(cause.into()),
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Ortres cannot use the managed policy at {}: {}. It will not start until an administrator fixes this.",
            self.path, self.reason
        )
    }
}

impl std::fmt::Display for ManagedPolicyFileError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ManagedPolicyFileError {}

/// `ManagedPolicyClient` literals (`@ortres/contracts`, line 66).
pub const MANAGED_POLICY_CLIENTS: [&str; 3] = ["desktop", "local-browser", "remote"];

/// `ManagedPolicyDocument` (fields this part reads/writes; excess keys rejected by callers' schemas).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ManagedPolicyDocument {
    #[serde(rename = "schemaVersion", default)]
    pub schema_version: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub support_url: Option<Value>,
    #[serde(
        rename = "supportUrl",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub support_url_camel: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<Value>,
}

/// `RegistryValue` (part 1, lines 154–157).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum RegistryValue {
    #[serde(rename = "REG_SZ")]
    RegSz { name: String, data: String },
    #[serde(rename = "REG_DWORD")]
    RegDword { name: String, data: i64 },
    #[serde(rename = "other")]
    Other { name: String },
}

impl RegistryValue {
    pub fn name(&self) -> &str {
        match self {
            Self::RegSz { name, .. } | Self::RegDword { name, .. } | Self::Other { name } => name,
        }
    }

    pub fn with_name(&self, name: String) -> Self {
        match self {
            Self::RegSz { data, .. } => Self::RegSz {
                name,
                data: data.clone(),
            },
            Self::RegDword { data, .. } => Self::RegDword { name, data: *data },
            Self::Other { .. } => Self::Other { name },
        }
    }
}

/// `RegistryKey` (part 1, lines 159–162).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RegistryKey {
    pub values: Vec<RegistryValue>,
    pub subkeys: Vec<String>,
}

/// `PolicyRegistryValue` (lines 354–357).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyRegistryValue {
    pub value: RegistryValue,
    /// The list subkey the value sits in, or "" for the policy key itself.
    pub key: String,
}

pub const MACOS_MANAGED_PREFERENCES_PATH: &str =
    "/Library/Managed Preferences/com.t3tools.t3code.plist";
pub const WINDOWS_POLICY_SUBKEY: &str = "SOFTWARE\\Policies\\T3Tools\\T3Code";
pub const WINDOWS_POLICY_KEY: &str = "HKLM\\SOFTWARE\\Policies\\T3Tools\\T3Code";
const PLUTIL: &str = "/usr/bin/plutil";

/// `WINDOWS_POLICY_VALUES` (lines 108–125): name -> (type, path).
pub fn windows_policy_values() -> Vec<(&'static str, &'static str, Vec<&'static str>)> {
    vec![
        ("Organization", "string", vec!["organization"]),
        ("SupportUrl", "string", vec!["supportUrl"]),
        ("Settings", "json", vec!["settings"]),
        ("MaxRuntimeMode", "string", vec!["limits", "maxRuntimeMode"]),
        ("Connect", "boolean", vec!["limits", "connect"]),
        ("WebhookTasks", "boolean", vec!["limits", "webhookTasks"]),
        (
            "BrowserCookieImport",
            "boolean",
            vec!["limits", "browserCookieImport"],
        ),
        ("PreviewTunnel", "boolean", vec!["limits", "previewTunnel"]),
        (
            "WorktreeLayoutCommands",
            "boolean",
            vec!["limits", "worktreeLayoutCommands"],
        ),
        (
            "ProviderInstances",
            "json",
            vec!["limits", "providers", "instances"],
        ),
        ("UpdatesMode", "string", vec!["limits", "updates", "mode"]),
        (
            "UpdatesFeedUrl",
            "string",
            vec!["limits", "updates", "feedUrl"],
        ),
        (
            "AllowNightly",
            "boolean",
            vec!["limits", "updates", "allowNightly"],
        ),
    ]
}

/// `WINDOWS_POLICY_LISTS` (lines 128–131).
pub fn windows_policy_lists() -> Vec<(&'static str, Vec<&'static str>)> {
    vec![
        ("Clients", vec!["limits", "clients"]),
        (
            "AllowedDrivers",
            vec!["limits", "providers", "allowedDrivers"],
        ),
    ]
}

/// `WINDOWS_POLICY_GROUPS` (lines 133–136): lists plus `Updates`.
pub fn windows_policy_group_path(name: &str) -> Option<Vec<&'static str>> {
    match name {
        "Clients" => Some(vec!["limits", "clients"]),
        "AllowedDrivers" => Some(vec!["limits", "providers", "allowedDrivers"]),
        "Updates" => Some(vec!["limits", "updates"]),
        _ => None,
    }
}

fn set_path(target: &mut MapOrValue, path: &[&str], value: Value) {
    // Mirrors `setPath`: descend creating objects, then assign the last segment.
    fn descend(node: &mut Value, path: &[&str], value: Value) {
        if path.len() == 1 {
            if let Value::Object(object) = node {
                object.insert(path[0].to_string(), value);
            }
            return;
        }
        if !matches!(node, Value::Object(_)) {
            *node = Value::Object(serde_json::Map::new());
        }
        let Value::Object(object) = node else {
            return;
        };
        let next = object
            .entry(path[0].to_string())
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
        descend(next, &path[1..], value);
    }
    descend(target, path, value);
}

type MapOrValue = Value;

fn dword_boolean(value: &RegistryValue) -> Option<bool> {
    match value {
        RegistryValue::RegDword { data, .. } => match data {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        },
        _ => None,
    }
}

/// `windowsPolicyDocument` result.
#[derive(Debug, Clone, PartialEq)]
pub enum WindowsPolicyDocumentResult {
    Document(Option<Value>),
    Error(String),
}

pub fn windows_policy_document(
    values: &[PolicyRegistryValue],
    known_drivers: &[&str],
) -> WindowsPolicyDocumentResult {
    // Registry names ignore case; a hand-written `organization` is still Organization.
    let canonical: HashMap<String, String> = windows_policy_values()
        .iter()
        .map(|(name, _, _)| (*name).to_lowercase())
        .chain(
            ["Clients", "AllowedDrivers", "Updates"]
                .iter()
                .map(|name| name.to_lowercase()),
        )
        .map(|lowered| {
            let original = windows_policy_values()
                .iter()
                .find(|(name, _, _)| name.to_lowercase() == lowered)
                .map(|(name, _, _)| *name)
                .or_else(|| {
                    ["Clients", "AllowedDrivers", "Updates"]
                        .iter()
                        .find(|name| name.to_lowercase() == lowered)
                        .copied()
                })
                .unwrap_or("");
            (lowered, original.to_string())
        })
        .collect();
    let values: Vec<PolicyRegistryValue> = values
        .iter()
        .map(|value| {
            if value.key.is_empty() {
                let name = canonical
                    .get(&value.value.name().to_lowercase())
                    .cloned()
                    .unwrap_or_else(|| value.value.name().to_string());
                PolicyRegistryValue {
                    value: value.value.with_name(name),
                    key: value.key.clone(),
                }
            } else {
                value.clone()
            }
        })
        .collect();

    let mut document = serde_json::Map::new();
    document.insert("schemaVersion".to_string(), Value::from(1));
    let mut lists: HashMap<String, Vec<String>> = HashMap::new();
    let mut disabled: Vec<Vec<&'static str>> = Vec::new();
    for value in &values {
        if !value.key.is_empty() || windows_policy_group_path(value.value.name()).is_none() {
            continue;
        }
        let Some(enabled) = dword_boolean(&value.value) else {
            return WindowsPolicyDocumentResult::Error(format!(
                "{} must be a DWORD of 0 or 1",
                value.value.name()
            ));
        };
        if !enabled {
            disabled.push(windows_policy_group_path(value.value.name()).unwrap_or_default());
        } else if windows_policy_lists()
            .iter()
            .any(|(name, _)| *name == value.value.name())
        {
            lists.insert(value.value.name().to_string(), Vec::new());
        }
    }
    let put = |document: &mut Value, path: &[&str], value: Value| {
        if !disabled
            .iter()
            .any(|prefix| prefix.iter().zip(path.iter()).all(|(a, b)| a == b))
        {
            set_path(document, path, value);
        }
    };

    let policy_values = windows_policy_values();
    let mut document_value = Value::Object(document);
    for value in &values {
        let name = value.value.name().to_string();
        let where_ = if value.key.is_empty() {
            name.clone()
        } else {
            format!("{}\\{}", value.key, name)
        };
        if !value.key.is_empty() {
            let Some(checked) = dword_boolean(&value.value) else {
                return WindowsPolicyDocumentResult::Error(format!(
                    "{where_} must be a DWORD of 0 or 1"
                ));
            };
            let list = lists.entry(value.key.clone()).or_default();
            if checked {
                let names: Vec<&str> = if value.key == "Clients" {
                    MANAGED_POLICY_CLIENTS.to_vec()
                } else {
                    known_drivers.to_vec()
                };
                let matched = names
                    .iter()
                    .find(|candidate| candidate.eq_ignore_ascii_case(&name))
                    .map(|candidate| (*candidate).to_string())
                    .unwrap_or(name.clone());
                list.push(matched);
            }
            continue;
        }
        if windows_policy_group_path(&name).is_some() {
            continue;
        }
        let Some((_, field_type, field_path)) = policy_values
            .iter()
            .find(|(candidate, _, _)| *candidate == name)
        else {
            return WindowsPolicyDocumentResult::Error(format!(
                "{name} is not an Ortres policy value"
            ));
        };
        if *field_type == "boolean" {
            let Some(flag) = dword_boolean(&value.value) else {
                return WindowsPolicyDocumentResult::Error(format!(
                    "{where_} must be a DWORD of 0 or 1"
                ));
            };
            put(&mut document_value, field_path, Value::Bool(flag));
            continue;
        }
        let RegistryValue::RegSz { data, .. } = &value.value else {
            return WindowsPolicyDocumentResult::Error(format!(
                "{where_} must be a string (REG_SZ)"
            ));
        };
        // Group Policy writes an empty string for a box left blank.
        if data.is_empty() {
            continue;
        }
        if *field_type == "string" {
            put(&mut document_value, field_path, Value::String(data.clone()));
            continue;
        }
        let Ok(parsed) = decode_json_exit(data) else {
            return WindowsPolicyDocumentResult::Error(format!("{where_} is not valid JSON"));
        };
        put(&mut document_value, field_path, parsed);
    }
    for (key, list) in &lists {
        if let Some((_, path)) = windows_policy_lists().iter().find(|(name, _)| name == key) {
            put(
                &mut document_value,
                path,
                Value::Array(
                    list.iter()
                        .map(|item| Value::String(item.clone()))
                        .collect(),
                ),
            );
        }
    }
    // Policies set to Disabled leave values behind that restrict nothing.
    if document_value
        .as_object()
        .is_some_and(|object| object.len() == 1)
    {
        return WindowsPolicyDocumentResult::Document(None);
    }
    // The schema would name `["organization"]`, which an admin cannot map to a Group Policy setting.
    if document_value
        .as_object()
        .is_some_and(|object| !object.contains_key("organization"))
    {
        return WindowsPolicyDocumentResult::Error(
            "set the Organization policy whenever another Ortres policy is set".to_string(),
        );
    }
    WindowsPolicyDocumentResult::Document(Some(document_value))
}

/// `decodeForcedExit` shape check: exactly `{ Forced: [{ mcx_preference_settings }] }`.
fn decode_forced(preferences: &Value) -> Option<Value> {
    let object = preferences.as_object()?;
    if object.len() != 1 {
        return None;
    }
    let forced = object.get("Forced")?.as_array()?;
    if forced.len() != 1 {
        return None;
    }
    let entry = forced.first()?.as_object()?;
    if entry.len() != 1 {
        return None;
    }
    entry.get("mcx_preference_settings").cloned()
}

// macOS writes `PayloadUUID` and `_manualProfile` beside the profile's own keys; no policy key
// starts with `Payload` or `_`, so dropping them cannot hide a restriction.
fn without_profile_keys(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| !key.starts_with("Payload") && !key.starts_with('_'))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ),
        other => other.clone(),
    }
}

/**
 * Installed managed preferences hold the profile's keys directly, but MCX-style profiles keep
 * them under `Forced[0].mcx_preference_settings`; read either rather than refuse a valid profile.
 */
pub fn unwrap_forced(json: &str) -> Value {
    let Ok(parsed) = decode_json_exit(json) else {
        return Value::String(json.to_string());
    };
    let preferences = without_profile_keys(&parsed);
    match decode_forced(&preferences) {
        Some(settings) => without_profile_keys(&settings),
        None => preferences,
    }
}

/// `decodeDocument`: validates a parsed value against the policy document shape.
pub fn decode_document_value(path: &str, raw: &Value) -> Result<Value, ManagedPolicyFileError> {
    // The strict schema (`onExcessProperty: "error"`) is enforced by ManagedPolicyDocument
    // decoding in part 1; here excess keys are only forbidden at the top level for the
    // known document fields.
    let known = [
        "schemaVersion",
        "organization",
        "supportUrl",
        "settings",
        "limits",
    ];
    if let Value::Object(object) = raw {
        for key in object.keys() {
            if !known.contains(&key.as_str()) {
                return Err(ManagedPolicyFileError::new(
                    path,
                    format!(
                        "it is not valid JSON or does not match the policy schema (Expected no excess property at [\"{key}\"])"
                    ),
                ));
            }
        }
    }
    Ok(raw.clone())
}

/// A decoded platform/file policy with its source path.
#[derive(Debug, Clone, PartialEq)]
pub struct SourcedPolicy {
    pub source: String,
    pub document: Value,
}

pub type ReadMachineKeyFn = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<Option<RegistryKey>, String>> + Send>>
        + Send
        + Sync,
>;
pub type FileExistsFn = Arc<dyn Fn(&str) -> Result<bool, String> + Send + Sync>;
pub type ReadFileFn = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// `readPlatformPolicy` dependencies (registry reader + spawner).
pub struct PlatformPolicyDeps {
    pub spawn: SpawnFn,
    pub read_machine_key: ReadMachineKeyFn,
    pub file_exists: FileExistsFn,
    pub read_file: ReadFileFn,
}

/// Read the policy a configuration profile or Group Policy set; absent means no such policy.
pub async fn read_platform_policy(
    deps: &PlatformPolicyDeps,
    platform: &str,
    known_drivers: &[&str],
) -> Result<Option<SourcedPolicy>, ManagedPolicyFileError> {
    if platform == "darwin" {
        let path = MACOS_MANAGED_PREFERENCES_PATH;
        let exists = (deps.file_exists)(path).map_err(|cause| {
            ManagedPolicyFileError::with_cause(path, "the profile cannot be checked", cause)
        })?;
        if !exists {
            return Ok(None);
        }
        let converted = run(
            &deps.spawn,
            PLUTIL,
            &["-convert", "json", "-o", "-", path],
            std::time::Duration::from_secs(10),
        )
        .await
        .map_err(|cause| {
            ManagedPolicyFileError::with_cause(path, "the profile cannot be read", cause)
        })?;
        if converted.exit_code != 0 {
            return Err(ManagedPolicyFileError::new(
                path,
                "the profile cannot be read",
            ));
        }
        let document = decode_document_value(path, &unwrap_forced(&converted.stdout))?;
        return Ok(Some(SourcedPolicy {
            source: path.to_string(),
            document,
        }));
    }
    if platform == "win32" {
        let path = WINDOWS_POLICY_KEY;
        let read_key = |subkey: &str| {
            let future = (deps.read_machine_key)(subkey.to_string());
            async move {
                future.await.map_err(|cause| {
                    if cause.starts_with("registry-api-unavailable") {
                        ManagedPolicyFileError::with_cause(
                            path,
                            "this Ortres install cannot load its registry reader; reinstall Ortres",
                            cause,
                        )
                    } else {
                        ManagedPolicyFileError::with_cause(
                            path,
                            format!("the registry cannot be read ({cause})"),
                            cause,
                        )
                    }
                })
            }
        };
        let refuse = |reason: String| ManagedPolicyFileError::new(path, reason);
        let Some(root) = read_key(WINDOWS_POLICY_SUBKEY).await? else {
            return Ok(None);
        };
        let json = root
            .values
            .iter()
            .find(|value| value.name().eq_ignore_ascii_case("policy"))
            .cloned();
        if let Some(json) = json {
            // Not Configured clears a list policy's values but can leave its empty subkey behind.
            let mut template_settings = root.values.len() > 1;
            if !template_settings {
                for subkey in &root.subkeys {
                    let child = read_key(&format!("{WINDOWS_POLICY_SUBKEY}\\{subkey}")).await?;
                    template_settings = child
                        .as_ref()
                        .is_some_and(|child| !child.values.is_empty() || !child.subkeys.is_empty());
                    if template_settings {
                        break;
                    }
                }
            }
            if template_settings {
                return Err(refuse(
                    "it holds both a Policy value and Group Policy settings; deploy the policy one way"
                        .to_string(),
                ));
            }
            let RegistryValue::RegSz { data, .. } = &json else {
                return Err(refuse(
                    "its Policy value is not a string (REG_SZ)".to_string(),
                ));
            };
            let document =
                decode_document_value(path, &decode_json_exit(data).unwrap_or(Value::Null))?;
            return Ok(Some(SourcedPolicy {
                source: path.to_string(),
                document,
            }));
        }
        let mut values: Vec<PolicyRegistryValue> = root
            .values
            .iter()
            .map(|value| PolicyRegistryValue {
                value: value.clone(),
                key: String::new(),
            })
            .collect();
        for subkey in &root.subkeys {
            // Registry names ignore case.
            let Some(list) = windows_policy_lists()
                .into_iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(subkey))
                .map(|(name, _)| name.to_string())
            else {
                return Err(refuse(format!("{subkey} is not an Ortres policy key")));
            };
            let Some(checkboxes) = read_key(&format!("{WINDOWS_POLICY_SUBKEY}\\{subkey}")).await?
            else {
                continue;
            };
            if let Some(first) = checkboxes.subkeys.first() {
                return Err(refuse(format!(
                    "{subkey}\\{first} is not an Ortres policy key"
                )));
            }
            values.extend(checkboxes.values.iter().map(|value| PolicyRegistryValue {
                value: value.clone(),
                key: list.clone(),
            }));
        }
        let built = windows_policy_document(&values, known_drivers);
        let document = match built {
            WindowsPolicyDocumentResult::Error(error) => return Err(refuse(error)),
            WindowsPolicyDocumentResult::Document(None) => return Ok(None),
            WindowsPolicyDocumentResult::Document(Some(document)) => document,
        };
        let document = decode_document_value(path, &document)?;
        return Ok(Some(SourcedPolicy {
            source: path.to_string(),
            document,
        }));
    }
    Ok(None)
}

/// `managedPolicyPath(platform)` (part 1, lines 36–47).
pub fn managed_policy_path(platform: &str) -> String {
    match platform {
        "darwin" => "/Library/Application Support/T3Code/policy.json".to_string(),
        "win32" => "C:\\Program Files\\T3Code\\policy.json".to_string(),
        _ => "/etc/t3code/policy.json".to_string(),
    }
}

/// `readManagedPolicyFile`: a missing file means no policy.
pub fn read_managed_policy_file(
    deps: &PlatformPolicyDeps,
    path: &str,
) -> Result<Option<Value>, ManagedPolicyFileError> {
    let exists = (deps.file_exists)(path).map_err(|cause| {
        ManagedPolicyFileError::with_cause(path, "the file cannot be checked", cause)
    })?;
    if !exists {
        return Ok(None);
    }
    let raw = (deps.read_file)(path).map_err(|cause| {
        ManagedPolicyFileError::with_cause(path, "the file cannot be read", cause)
    })?;
    let parsed = decode_json_exit(&raw).map_err(|cause| {
        ManagedPolicyFileError::with_cause(
            path,
            "it is not valid JSON or does not match the policy schema",
            cause,
        )
    })?;
    Ok(Some(decode_document_value(path, &parsed)?))
}

/**
 * Read the machine's policy from wherever an administrator put it: a configuration profile on
 * macOS, the Policies registry key on Windows, or the policy file. Two sources are refused rather
 * than merged, so what applies is never a mix nobody wrote.
 */
pub async fn read_managed_policy(
    deps: &PlatformPolicyDeps,
    platform: &str,
    known_drivers: &[&str],
) -> Result<Option<SourcedPolicy>, ManagedPolicyFileError> {
    let file_path = managed_policy_path(platform);
    let platform_policy = read_platform_policy(deps, platform, known_drivers).await?;
    let file = read_managed_policy_file(deps, &file_path)?;
    if let (Some(platform_policy), Some(_)) = (&platform_policy, &file) {
        return Err(ManagedPolicyFileError::new(
            &platform_policy.source,
            format!("a policy file at {file_path} also exists; deploy the policy one way"),
        ));
    }
    Ok(match platform_policy {
        Some(policy) => Some(policy),
        None => file.map(|document| SourcedPolicy {
            source: file_path.clone(),
            document,
        }),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn value(name: &str, data: &str) -> PolicyRegistryValue {
        PolicyRegistryValue {
            value: RegistryValue::RegSz {
                name: name.to_string(),
                data: data.to_string(),
            },
            key: String::new(),
        }
    }

    fn dword(name: &str, data: i64) -> PolicyRegistryValue {
        PolicyRegistryValue {
            value: RegistryValue::RegDword {
                name: name.to_string(),
                data,
            },
            key: String::new(),
        }
    }

    fn list_value(list: &str, name: &str, data: i64) -> PolicyRegistryValue {
        PolicyRegistryValue {
            value: RegistryValue::RegDword {
                name: name.to_string(),
                data,
            },
            key: list.to_string(),
        }
    }

    // TS: "builds the policy from the values the Group Policy template writes" (in-scope mapper)
    #[test]
    fn windows_policy_document_builds_values_lists_and_gates() {
        let values = vec![
            value("Organization", "Acme"),
            dword("Connect", 1),
            value("MaxRuntimeMode", "supervised"),
            value(
                "Settings",
                r#"{"textGenerationModelSelection":{"instanceId":"i","model":"m"}}"#,
            ),
            list_value("Clients", "desktop", 1),
            list_value("Clients", "remote", 0),
            list_value("AllowedDrivers", "codex", 1),
        ];
        let built = windows_policy_document(&values, &["codex", "claude-code"]);
        let WindowsPolicyDocumentResult::Document(Some(document)) = built else {
            panic!("expected document, got {built:?}");
        };
        assert_eq!(document["organization"], serde_json::json!("Acme"));
        assert_eq!(document["limits"]["connect"], serde_json::json!(true));
        assert_eq!(
            document["limits"]["maxRuntimeMode"],
            serde_json::json!("supervised")
        );
        assert_eq!(
            document["limits"]["clients"],
            serde_json::json!(["desktop"])
        );
        assert_eq!(
            document["limits"]["providers"]["allowedDrivers"],
            serde_json::json!(["codex"])
        );
        assert_eq!(
            document["settings"]["textGenerationModelSelection"]["model"],
            serde_json::json!("m")
        );
    }

    #[test]
    fn windows_policy_document_errors_and_disabled_groups() {
        assert_eq!(
            windows_policy_document(&[value("Organization", "Acme"), dword("Connect", 2)], &[]),
            WindowsPolicyDocumentResult::Error("Connect must be a DWORD of 0 or 1".to_string())
        );
        assert_eq!(
            windows_policy_document(&[dword("Connect", 1)], &[]),
            WindowsPolicyDocumentResult::Error(
                "set the Organization policy whenever another Ortres policy is set".to_string()
            )
        );
        assert_eq!(
            windows_policy_document(&[value("Bogus", "x")], &[]),
            WindowsPolicyDocumentResult::Error("Bogus is not an Ortres policy value".to_string())
        );
        assert_eq!(
            windows_policy_document(&[value("Settings", "not json")], &[]),
            WindowsPolicyDocumentResult::Error("Settings is not valid JSON".to_string())
        );
        // Disabled groups suppress their lists; an all-disabled policy sets nothing.
        assert_eq!(
            windows_policy_document(
                &[
                    dword("AllowedDrivers", 0),
                    list_value("AllowedDrivers", "codex", 1)
                ],
                &["codex"]
            ),
            WindowsPolicyDocumentResult::Document(None)
        );
        assert_eq!(
            windows_policy_document(&[], &[]),
            WindowsPolicyDocumentResult::Document(None)
        );
        // Empty strings are blank boxes and are skipped.
        assert_eq!(
            windows_policy_document(&[value("Organization", "")], &[]),
            WindowsPolicyDocumentResult::Document(None)
        );
        // Registry names ignore case at the policy key.
        let cased = windows_policy_document(&[value("organization", "Acme")], &[]);
        assert!(matches!(
            cased,
            WindowsPolicyDocumentResult::Document(Some(_))
        ));
    }

    #[test]
    fn unwrap_forced_reads_both_profile_shapes() {
        let direct =
            unwrap_forced(r#"{"organization":"Acme","PayloadUUID":"u","_manualProfile":{}}"#);
        assert_eq!(direct["organization"], serde_json::json!("Acme"));
        assert!(direct.get("PayloadUUID").is_none());

        let mcx = unwrap_forced(
            r#"{"Forced":[{"mcx_preference_settings":{"organization":"Acme","PayloadType":"x"}}]}"#,
        );
        assert_eq!(mcx["organization"], serde_json::json!("Acme"));
        assert!(mcx.get("PayloadType").is_none());

        // Garbage stays the raw string for the strict decoder to reject downstream.
        assert_eq!(
            unwrap_forced("not json"),
            Value::String("not json".to_string())
        );
        // Excess keys beside the wrapper decode as a plain document.
        let excess = unwrap_forced(r#"{"Forced":[{"mcx_preference_settings":{"a":1}}],"extra":1}"#);
        assert_eq!(excess["extra"], serde_json::json!(1));
    }

    #[test]
    fn set_path_dword_and_json_helpers() {
        let mut document = Value::Object(serde_json::Map::new());
        set_path(
            &mut document,
            &["limits", "providers", "instances"],
            serde_json::json!({"a": 1}),
        );
        assert_eq!(
            document["limits"]["providers"]["instances"]["a"],
            serde_json::json!(1)
        );

        assert_eq!(
            dword_boolean(&RegistryValue::RegDword {
                name: "x".into(),
                data: 0
            }),
            Some(false)
        );
        assert_eq!(
            dword_boolean(&RegistryValue::RegDword {
                name: "x".into(),
                data: 1
            }),
            Some(true)
        );
        assert_eq!(
            dword_boolean(&RegistryValue::RegDword {
                name: "x".into(),
                data: 2
            }),
            None
        );
        assert_eq!(
            dword_boolean(&RegistryValue::RegSz {
                name: "x".into(),
                data: "1".into()
            }),
            None
        );
        assert_eq!(
            decode_json_exit("{\"a\":1}").expect("json")["a"],
            serde_json::json!(1)
        );
        assert!(decode_json_exit("oops").is_err());
    }

    #[test]
    fn managed_paths_and_error_messages_match_ts() {
        assert_eq!(
            managed_policy_path("darwin"),
            "/Library/Application Support/T3Code/policy.json"
        );
        assert_eq!(
            managed_policy_path("win32"),
            "C:\\Program Files\\T3Code\\policy.json"
        );
        assert_eq!(managed_policy_path("linux"), "/etc/t3code/policy.json");
        assert_eq!(
            WINDOWS_POLICY_KEY,
            "HKLM\\SOFTWARE\\Policies\\T3Tools\\T3Code"
        );
        assert_eq!(
            MACOS_MANAGED_PREFERENCES_PATH,
            "/Library/Managed Preferences/com.t3tools.t3code.plist"
        );
        let error =
            ManagedPolicyFileError::new("/etc/t3code/policy.json", "the file cannot be read");
        assert_eq!(
            error.message(),
            "Ortres cannot use the managed policy at /etc/t3code/policy.json: the file cannot be read. It will not start until an administrator fixes this."
        );
        assert_eq!(
            MANAGED_POLICY_CLIENTS,
            ["desktop", "local-browser", "remote"]
        );
    }
}
