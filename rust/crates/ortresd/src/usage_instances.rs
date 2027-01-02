//! What `server.getUsageSummary` reads off the host before it scans, as
//! `UsageService` (apps/server/src/usage/UsageService.ts) builds it in Node: every built-in usage
//! driver's instances (`usageInstances`), whether a Muse binary resolves
//! (`MuseUsageHome.resolve`), whether a Cursor instance has an API key
//! (`CursorUsageAccounts.scan`) and the host id. `None` hands the request to Node.
//!
//! Each instance's config is decoded only as far as this port can promise Node's
//! `Schema.decodeUnknownOption(driver.configSchema)`: a field it does not check exactly (a
//! `customModels` entry that is not a string, say) hands back. The environment is Node's own
//! (`HostProcess.Environment`): ortresd's, which Node inherits, with the `ORTRES_`/`T3CODE_`
//! aliases `bin.ts` applies. A sensitive variable, whose value is a stored secret, hands back.
//!
//! Without Node there is nobody to hand back to: a secret counts as unset, and what the settings
//! already hold is not checked again. Cursor's accounts are then read here, over its HTTPS API.

use crate::list_folders::is_js_space;
use crate::usage_codex::CodexDirectoryConfig;
use crate::usage_service::{DriverInstances, UsageInstance};
use ortres_provider::provider_cursor::server_account_usage::CursorAccountUsageReader;
use ortres_provider::provider_cursor::server_credential_store::unexpired_api_key;
use ortres_provider::provider_cursor::server_cursor_account_reader::CursorAccountReader;
use ortres_provider::provider_cursor::server_cursor_usage_accounts::{
    CursorUsageAccounts, ProviderUsageScan, ScanInput, UsageInstanceInput,
};
use ortres_shared::app_image_runtime_env::strip_app_image_runtime_env;
use ortres_shared::host_process::repaired_environment;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// `HOME_PATH_VARIABLES` (pathExpansion.ts): values `expandHomeVariable` expands.
const HOME_PATH_VARIABLES: [&str; 3] = ["CODEX_HOME", "CLAUDE_CONFIG_DIR", "GROK_HOME"];

/// Node's process environment, as an ordered list of names and values.
pub type HostEnvironment = Vec<(String, String)>;

/// What the host gives every instance.
pub struct Host<'a> {
    /// `HostProcess.Environment`.
    pub environment: &'a HostEnvironment,
    /// `HostProcess.HomeDirectory` (the sidecar's `homeDir`).
    pub home: &'a str,
    /// `ServerConfig.secretsDir`.
    pub secrets_dir: &'a Path,
    /// `process.platform === "win32"`.
    pub windows: bool,
}

/// Node's process environment: this process's, with `applyOrtresEnvAliases`. `None` when a name
/// or value is not UTF-8 (Node would read it lossily) or an AppImage runtime is set
/// (`stripAppImageRuntimeEnv` rewrites it). Without Node both are done here.
pub fn node_environment() -> Option<HostEnvironment> {
    let mut list: ortres_shared::ortres_env::EnvList = Vec::new();
    if ortres_fs::collation::alone() {
        let lossy = |text: std::ffi::OsString| text.to_string_lossy().into_owned();
        list.extend(std::env::vars_os().map(|(name, value)| (lossy(name), Some(lossy(value)))));
        let list = strip_app_image_runtime_env(&list);
        return Some(as_node_reads(list));
    }
    for (name, value) in std::env::vars_os() {
        list.push((name.into_string().ok()?, Some(value.into_string().ok()?)));
    }
    if list
        .iter()
        .any(|(name, _)| name == "APPIMAGE" || name == "APPDIR")
    {
        return None;
    }
    Some(as_node_reads(list))
}

fn as_node_reads(list: ortres_shared::ortres_env::EnvList) -> HostEnvironment {
    let mut list = repaired_environment().merged(list);
    // For this server's own helper, which reads it from the process.
    list.retain(|(name, _)| name != "ORTRES_FALLBACK_NODE_PATH");
    ortres_shared::ortres_env::apply_ortres_env_aliases(&mut list, &mut |_| {});
    list.into_iter()
        .filter_map(|(name, value)| Some((name, value?)))
        .collect()
}

/// JavaScript's `String.prototype.trim`.
fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

fn lookup<'a>(environment: &'a HostEnvironment, name: &str) -> Option<&'a str> {
    environment
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

/// The usage host id: a trimmed `ORTRES_HOST_ID`, else the trimmed `<baseDir>/usage-host-id`,
/// which the first usage request makes from `hostname`, so that a computer renamed later stays the
/// same one. The hostname itself when the file can be neither read nor written.
pub fn host_id(environment: &HostEnvironment, base_dir: &Path, hostname: &str) -> String {
    if let Some(explicit) = lookup(environment, "ORTRES_HOST_ID").map(js_trim)
        && !explicit.is_empty()
    {
        return explicit.to_string();
    }
    let path = base_dir.join("usage-host-id");
    let raw = match std::fs::read(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            write_host_id(base_dir, &path, hostname).and_then(|()| std::fs::read(&path))
        }
        raw => raw,
    };
    let text = raw
        .map(|raw| String::from_utf8_lossy(&raw).into_owned())
        .unwrap_or_default();
    match js_trim(&text) {
        "" => hostname.to_string(),
        id => id.to_string(),
    }
}

/// Publishes the complete file without replacing the one another server wrote meanwhile.
fn write_host_id(base_dir: &Path, path: &Path, hostname: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(base_dir)?;
    let draft = base_dir.join(format!("usage-host-id.{}", uuid::Uuid::new_v4()));
    let linked = std::fs::write(&draft, format!("{hostname}\n"))
        .and_then(|()| std::fs::hard_link(&draft, path));
    let _ = std::fs::remove_file(&draft);
    match linked {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        linked => linked,
    }
}

/// A canonical array index, which `Object.entries` lists before every other key.
pub(crate) fn is_array_index(key: &str) -> bool {
    key.parse::<u32>()
        .is_ok_and(|index| index != u32::MAX && index.to_string() == key)
}

/// One instance's config and environment entries, as `usageInstances` reads them.
struct Entry<'a> {
    instance_id: String,
    config: Option<&'a Value>,
    environment: Option<&'a Vec<Value>>,
}

/// `resolveProviderInstanceEnabled`. `None` for a flag Node's settings would not hold.
pub(crate) fn is_enabled(instance: &Map<String, Value>, driver: &str) -> Option<bool> {
    let enabled = match instance.get("enabled") {
        None => None,
        Some(value) => Some(value.as_bool()?),
    };
    let config = instance
        .get("config")
        .and_then(|config| config.get("enabled"))
        .and_then(Value::as_bool);
    if enabled == Some(false) || config == Some(false) {
        return Some(false);
    }
    // `DEFAULT_DISABLED_PROVIDER_DRIVERS` holds every usage driver but this one.
    Some(enabled.or(config).unwrap_or(driver == "acpRegistry"))
}

/// `isKiloAcpAgent` over the decoded config, which `kiloUsageReader.readsInstance` asks.
fn runs_kilo(config: Option<&Value>, is_alone: bool) -> Option<bool> {
    let Some(config) = decode_for(config, ACP_REGISTRY_FIELDS, is_alone).ok()? else {
        return Some(false);
    };
    let source = text(&config, "source");
    if source.is_empty() || source == "registry" {
        return Some(matches!(
            text(&config, "agentId").as_str(),
            "kilo" | "kilo-code"
        ));
    }
    let command = text(&config, "commandPath").to_ascii_lowercase();
    let name = command.rsplit(['/', '\\']).next().unwrap_or_default();
    let stem = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".cmd"))
        .unwrap_or(name);
    Some(matches!(stem, "kilo" | "kilocode"))
}

/// The instances some project turns on, which `deriveProviderInstanceConfigMap` counts as on.
fn turned_on_by_projects(settings: &Value) -> HashSet<&str> {
    settings
        .get("projectSettingsOverrides")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(Map::values)
        .filter_map(|project| project.get("providerInstances")?.as_object())
        .flatten()
        .filter(|(_, instance)| instance.get("enabled") == Some(&Value::Bool(true)))
        .map(|(id, _)| id.as_str())
        .collect()
}

/// `Object.entries(settings.providerInstances)` for `driver`, then the driver's default instance.
/// Empty unless one of them is turned on (and, for the ACP driver, runs Kilo).
fn entries<'a>(
    instances: &'a Map<String, Value>,
    turned_on: &HashSet<&str>,
    driver: &str,
    is_alone: bool,
) -> Option<Vec<Entry<'a>>> {
    let mut out = Vec::new();
    // Of the usage drivers only this one has no default instance.
    let mut connected =
        driver != "acpRegistry" && !instances.contains_key(driver) && turned_on.contains(driver);
    for (id, instance) in instances {
        let instance = instance.as_object()?;
        if instance.get("driver").and_then(Value::as_str)? != driver {
            continue;
        }
        if (is_enabled(instance, driver)? || turned_on.contains(id.as_str()))
            && (driver != "acpRegistry"
                || runs_kilo(
                    instance.get("config").filter(|config| !config.is_null()),
                    is_alone,
                )?)
        {
            connected = true;
        }
        let environment = match instance.get("environment") {
            None => None,
            Some(value) => Some(value.as_array()?),
        };
        out.push(Entry {
            instance_id: id.clone(),
            config: instance.get("config").filter(|config| !config.is_null()),
            environment,
        });
    }
    if !connected {
        return Some(Vec::new());
    }
    out.push(Entry {
        instance_id: driver.to_string(),
        config: None,
        environment: None,
    });
    Some(out)
}

/// `mergeProviderInstanceEnvironment(instance.environment, hostEnvironment)`. Without variables
/// Node hands out `process.env` itself, which reads names without regard to case on Windows;
/// those instances also get each name's upper-case spelling.
pub(crate) fn merged_environment(
    variables: Option<&Vec<Value>>,
    host: &Host<'_>,
) -> Option<HashMap<String, String>> {
    merged_environment_for(variables, host, ortres_fs::collation::alone())
}

fn merged_environment_for(
    variables: Option<&Vec<Value>>,
    host: &Host<'_>,
    is_alone: bool,
) -> Option<HashMap<String, String>> {
    let mut next: Vec<(String, String)> = host.environment.clone();
    let variables = variables.filter(|variables| !variables.is_empty());
    match variables {
        None => {
            let mut map: HashMap<String, String> = next.into_iter().collect();
            if host.windows {
                let names: Vec<(String, String)> = map
                    .iter()
                    .map(|(name, value)| (name.to_uppercase(), value.clone()))
                    .collect();
                for (upper, value) in names {
                    map.entry(upper).or_insert(value);
                }
            }
            Some(map)
        }
        Some(variables) => {
            for variable in variables {
                let variable = variable.as_object()?;
                // A stored secret: its value is not in the file.
                let is_secret = variable.get("sensitive").and_then(Value::as_bool) != Some(false)
                    || variable.contains_key("secret");
                if is_secret && !is_alone {
                    return None;
                }
                let name = variable.get("name")?.as_str()?;
                let name = if host.windows {
                    name.to_uppercase()
                } else {
                    name.to_string()
                };
                if host.windows {
                    next.retain(|(key, _)| key.to_uppercase() != name);
                } else {
                    next.retain(|(key, _)| *key != name);
                }
                if is_secret {
                    continue;
                }
                let value = variable.get("value")?.as_str()?;
                let value = if HOME_PATH_VARIABLES.contains(&name.as_str()) {
                    ortres_paths::expand_home_path(value, host.home)
                } else {
                    value.to_string()
                };
                next.push((name, value));
            }
            Some(next.into_iter().collect())
        }
    }
}

/// A decoded config: each field present, by name.
pub(crate) type Decoded = HashMap<String, Value>;

/// A config field's decoded value, or `Err(())` when Rust cannot promise Node's decode.
type Field<T> = Result<Option<T>, ()>;

/// Each field one of the decoded configs below checks.
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Boolean,
    /// `Schema.String`.
    String,
    /// `TrimmedString` and `makeBinaryPathSetting`.
    Trimmed,
    Literals(&'static [&'static str]),
    /// Claude's `autoCompactWindow`: `TrimmedString` matching `^(?:|[1-9]\d{5}|1000000)$`.
    AutoCompactWindow,
    /// `Schema.Array(CustomModelSetting)`: only string entries are read here.
    CustomModels,
    /// `Schema.Array(Schema.String)`.
    Strings,
}

/// `Schema.decodeUnknownOption(schema)(config ?? {})` for a struct of `fields`, giving each
/// field's decoded value (`Value::Null` when absent). `Ok(None)`: the decode fails. `Err`: hand
/// back.
pub(crate) fn decode(
    config: Option<&Value>,
    fields: &[(&str, Kind)],
) -> Result<Option<Decoded>, ()> {
    decode_for(config, fields, ortres_fs::collation::alone())
}

fn decode_for(
    config: Option<&Value>,
    fields: &[(&str, Kind)],
    is_alone: bool,
) -> Result<Option<Decoded>, ()> {
    let empty = Map::new();
    let config = match config {
        None => &empty,
        Some(Value::Object(config)) => config,
        Some(_) => return Ok(None),
    };
    let mut decoded = HashMap::new();
    for (name, kind) in fields {
        let Some(value) = config.get(*name) else {
            continue;
        };
        let field: Field<Value> = match (kind, value) {
            (Kind::Boolean, Value::Bool(_)) => Ok(Some(value.clone())),
            (Kind::String, Value::String(_)) => Ok(Some(value.clone())),
            (Kind::Trimmed, Value::String(text)) => Ok(Some(Value::String(js_trim(text).into()))),
            (Kind::Literals(allowed), Value::String(text)) => {
                Ok(allowed.contains(&text.as_str()).then(|| value.clone()))
            }
            (Kind::AutoCompactWindow, Value::String(text)) => {
                let trimmed = js_trim(text);
                let digits = trimmed.chars().all(|c| c.is_ascii_digit());
                let valid = trimmed.is_empty()
                    || trimmed == "1000000"
                    || (digits && trimmed.len() == 6 && !trimmed.starts_with('0'));
                Ok(valid.then(|| Value::String(trimmed.into())))
            }
            (Kind::CustomModels, Value::Array(items)) => {
                if items.iter().all(Value::is_string) {
                    Ok(Some(value.clone()))
                } else if items
                    .iter()
                    .all(|item| item.is_string() || item.is_object())
                {
                    // `CustomModelEntry` is not checked here.
                    if is_alone {
                        Ok(Some(value.clone()))
                    } else {
                        Err(())
                    }
                } else {
                    Ok(None)
                }
            }
            (Kind::Strings, Value::Array(items)) => {
                Ok(items.iter().all(Value::is_string).then(|| value.clone()))
            }
            _ => Ok(None),
        };
        match field? {
            Some(value) => {
                decoded.insert((*name).to_string(), value);
            }
            None => return Ok(None),
        }
    }
    Ok(Some(decoded))
}

const ENABLED: (&str, Kind) = ("enabled", Kind::Boolean);
const BINARY_PATH: (&str, Kind) = ("binaryPath", Kind::Trimmed);
const CUSTOM_MODELS: (&str, Kind) = ("customModels", Kind::CustomModels);
const TOOL_PROFILES: &[&str] = &["auto", "full", "lean"];

/// `ClaudeSettings`.
pub(crate) const CLAUDE_FIELDS: &[(&str, Kind)] = &[
    ENABLED,
    BINARY_PATH,
    ("homePath", Kind::Trimmed),
    CUSTOM_MODELS,
    ("launchArgs", Kind::String),
    ("autoCompactWindow", Kind::AutoCompactWindow),
    (
        "idleCompaction",
        Kind::Literals(&["default", "onReturn", "beforeCacheExpires", "off"]),
    ),
];

/// `CodexSettings`.
pub(crate) const CODEX_FIELDS: &[(&str, Kind)] = &[
    ("setupMode", Kind::Literals(&["managed", "existing"])),
    ENABLED,
    BINARY_PATH,
    ("homePath", Kind::Trimmed),
    ("shadowHomePath", Kind::Trimmed),
    ("launchArgs", Kind::Trimmed),
    CUSTOM_MODELS,
];

/// `PiSettings` and `OmpSettings`.
const PI_FIELDS: &[(&str, Kind)] = &[
    ENABLED,
    BINARY_PATH,
    ("launchArgs", Kind::Trimmed),
    ("toolProfile", Kind::Literals(TOOL_PROFILES)),
    CUSTOM_MODELS,
];

/// `MuseSettings`.
const MUSE_FIELDS: &[(&str, Kind)] = &[ENABLED, BINARY_PATH, CUSTOM_MODELS];

/// `AcpRegistrySettings`.
const ACP_REGISTRY_FIELDS: &[(&str, Kind)] = &[
    (
        "source",
        Kind::Literals(&["registry", "local", "m3-native"]),
    ),
    ENABLED,
    ("agentId", Kind::Trimmed),
    ("commandPath", Kind::Trimmed),
    ("commandArgs", Kind::Strings),
    ("authMethodId", Kind::Trimmed),
    ("thinking", Kind::Trimmed),
    (
        "distribution",
        Kind::Literals(&["auto", "binary", "npx", "uvx"]),
    ),
    CUSTOM_MODELS,
];

pub(crate) fn text(decoded: &HashMap<String, Value>, name: &str) -> String {
    decoded
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Every built-in usage driver's instances as `usageInstances` builds them from `settings`
/// (`server.getSettings`'s answer, whose instance configs are as stored), with
/// `muse_installed` and `cursor_has_api_key` filled in.
pub fn driver_instances(settings: &Value, host: &Host<'_>) -> Option<DriverInstances> {
    driver_instances_for(settings, host, ortres_fs::collation::alone())
}

fn driver_instances_for(
    settings: &Value,
    host: &Host<'_>,
    is_alone: bool,
) -> Option<DriverInstances> {
    let empty = Map::new();
    let configured = match settings.get("providerInstances") {
        None => &empty,
        Some(value) => value.as_object()?,
    };
    // Only their order differs, which nothing without Node has to match.
    if !is_alone && configured.keys().any(|key| is_array_index(key)) {
        return None;
    }
    // A project can turn an instance on by itself, which this port resolves only without Node.
    if !is_alone
        && let Some(projects) = settings.get("projectSettingsOverrides")
        && projects
            .as_object()?
            .values()
            .any(|project| project.get("providerInstances").is_some())
    {
        return None;
    }
    let turned_on = turned_on_by_projects(settings);
    let instances = |driver: &str| -> Option<Vec<(UsageInstance, Option<&Value>)>> {
        entries(configured, &turned_on, driver, is_alone)?
            .into_iter()
            .map(|entry| {
                Some((
                    UsageInstance {
                        environment: merged_environment_for(entry.environment, host, is_alone)?,
                        instance_id: entry.instance_id,
                    },
                    entry.config,
                ))
            })
            .collect()
    };
    let plain = |driver: &str| -> Option<Vec<UsageInstance>> {
        Some(
            instances(driver)?
                .into_iter()
                .map(|(instance, _)| instance)
                .collect(),
        )
    };
    let decoded = |driver: &str,
                   fields: &[(&str, Kind)]|
     -> Option<Vec<(UsageInstance, Option<Decoded>)>> {
        instances(driver)?
            .into_iter()
            .map(|(instance, config)| Some((instance, decode_for(config, fields, is_alone).ok()?)))
            .collect()
    };

    let claude = decoded("claudeAgent", CLAUDE_FIELDS)?
        .into_iter()
        .map(|(instance, config)| (instance, config.map(|config| text(&config, "homePath"))))
        .collect();
    let codex = decoded("codex", CODEX_FIELDS)?
        .into_iter()
        .map(|(instance, config)| {
            let config = config.map(|config| CodexDirectoryConfig {
                setup_mode: text(&config, "setupMode"),
                home_path: text(&config, "homePath"),
            });
            (instance, config)
        })
        .collect();
    let launch_args = |driver: &str| -> Option<Vec<(UsageInstance, Option<String>)>> {
        Some(
            decoded(driver, PI_FIELDS)?
                .into_iter()
                .map(|(instance, config)| {
                    (instance, config.map(|config| text(&config, "launchArgs")))
                })
                .collect(),
        )
    };
    let muse = decoded("muse", MUSE_FIELDS)?;
    let mut muse_installed = false;
    let mut muse_binaries = Vec::new();
    for (instance, config) in muse {
        // `config?.binaryPath ?? "muse"`; `makeBinaryPathSetting` turns "" into "muse".
        let binary = config
            .as_ref()
            .map(|config| text(config, "binaryPath"))
            .filter(|binary| !binary.is_empty())
            .unwrap_or_else(|| "muse".to_string());
        let binary = ortres_paths::expand_home_path(&binary, host.home);
        match may_resolve_executable(&binary, &instance.environment, host.windows) {
            Some(true) => {
                muse_installed = true;
                muse_binaries.push((instance, binary));
            }
            Some(false) => {}
            None if is_alone => {}
            None => return None,
        }
    }
    let cursor = plain("cursor")?;
    let mut cursor_has_api_key = false;
    for instance in &cursor {
        if instance
            .env("CURSOR_API_KEY")
            .is_some_and(|key| !js_trim(key).is_empty())
            || may_have_stored_cursor_key(host.secrets_dir, &instance.instance_id)
        {
            cursor_has_api_key = true;
        }
    }
    Some(DriverInstances {
        claude,
        codex,
        grok: plain("grok")?,
        pi: launch_args("pi")?,
        omp: launch_args("omp")?,
        opencode: plain("opencode")?,
        muse_installed: Some(muse_installed),
        muse: muse_binaries,
        antigravity: plain("antigravity")?,
        cursor,
        cursor_has_api_key: Some(cursor_has_api_key),
        kilo: plain("acpRegistry")?,
        ..DriverInstances::default()
    })
}

/// Where `ProviderCredentialStore.make("cursor", instanceId)` keeps a sign-in.
fn cursor_sign_in_file(secrets_dir: &Path, instance_id: &str) -> PathBuf {
    let driver = "cursor";
    let binding = format!("{}:{driver}{instance_id}", driver.len());
    let hash = hex::encode(Sha256::digest(binding.as_bytes()));
    secrets_dir.join(format!("provider-auth-{hash}.bin"))
}

/// Whether that store may find a sign-in: anything but a missing file, which is not read.
fn may_have_stored_cursor_key(secrets_dir: &Path, instance_id: &str) -> bool {
    !matches!(
        std::fs::symlink_metadata(cursor_sign_in_file(secrets_dir, instance_id)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

/// The probe environment's `PATH` and `PATHEXT` as `resolveSpawnExecutableWithNode` reads them.
/// Muse's reader merges the instance's variables onto the host's again, so on Windows every name
/// is upper-cased; two spellings with different values hand back.
fn probe_variable(
    environment: &HashMap<String, String>,
    name: &str,
    windows: bool,
) -> Result<Option<String>, ()> {
    if !windows {
        if name == "PATH" {
            for spelling in ["PATH", "Path", "path"] {
                if let Some(value) = environment.get(spelling) {
                    return Ok(Some(value.clone()));
                }
            }
            return Ok(None);
        }
        return Ok(environment.get(name).cloned());
    }
    let mut found: Option<&String> = None;
    for (key, value) in environment {
        if key.to_uppercase() != name {
            continue;
        }
        match found {
            Some(previous) if previous != value => return Err(()),
            _ => found = Some(value),
        }
    }
    Ok(found.cloned())
}

/// `resolveWindowsPathExtensions`.
fn windows_path_extensions(raw: Option<&str>) -> Vec<String> {
    let fallback = || {
        [".COM", ".EXE", ".BAT", ".CMD"]
            .map(str::to_string)
            .to_vec()
    };
    let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
        return fallback();
    };
    let mut parsed: Vec<String> = Vec::new();
    for entry in raw.split(';') {
        let trimmed = js_trim(entry);
        if trimmed.is_empty() {
            continue;
        }
        let upper = trimmed.to_uppercase();
        let extension = if upper.starts_with('.') {
            upper
        } else {
            format!(".{upper}")
        };
        if !parsed.contains(&extension) {
            parsed.push(extension);
        }
    }
    if parsed.is_empty() {
        fallback()
    } else {
        parsed
    }
}

/// `resolveCommandCandidates`, without the lower-case spellings: Windows names match without
/// regard to ASCII case.
fn command_candidates(command: &str, extensions: &[String], windows: bool) -> Vec<String> {
    if !windows {
        return vec![command.to_string()];
    }
    let extension = Path::new(command)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| format!(".{}", extension.to_uppercase()));
    if let Some(extension) = extension
        && extensions.contains(&extension)
    {
        return vec![command.to_string()];
    }
    extensions
        .iter()
        .map(|extension| format!("{command}{extension}"))
        .collect()
}

/// Whether anything stands at `path` (a dangling link included). `None` when that is unknown.
fn exists(path: &Path) -> Option<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Some(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

/// Whether `SpawnExecutableResolution` (`resolveSpawnExecutableWithNode`) may resolve `command`
/// in Muse's probe environment. `Some(false)` only when no candidate path it would test exists at
/// all, which no executable check can turn into a match; `None` hands back.
fn may_resolve_executable(
    command: &str,
    environment: &HashMap<String, String>,
    windows: bool,
) -> Option<bool> {
    let extensions = if windows {
        windows_path_extensions(
            probe_variable(environment, "PATHEXT", true)
                .ok()?
                .as_deref(),
        )
    } else {
        Vec::new()
    };
    let candidates = command_candidates(command, &extensions, windows);
    if command.contains('/') || command.contains('\\') {
        // Relative to the server's working directory, or normalized by `path.join`.
        let path = Path::new(command);
        if !path.is_absolute()
            || path.components().any(|component| {
                matches!(
                    component,
                    std::path::Component::ParentDir | std::path::Component::CurDir
                )
            })
        {
            return None;
        }
        for candidate in &candidates {
            if exists(Path::new(candidate))? {
                return Some(true);
            }
        }
        return Some(false);
    }
    let path_value = probe_variable(environment, "PATH", windows)
        .ok()?
        .unwrap_or_default();
    let delimiter = if windows { ';' } else { ':' };
    for entry in path_value.split(delimiter) {
        let entry = if windows {
            js_trim(entry).trim_matches('"')
        } else {
            entry
        };
        if entry.is_empty() {
            // A raw empty POSIX component of a nonempty PATH is the working directory.
            if !windows && !path_value.is_empty() {
                return None;
            }
            continue;
        }
        let directory = Path::new(entry);
        if !directory.is_absolute() {
            return None;
        }
        for candidate in &candidates {
            if exists(&directory.join(candidate))? {
                return Some(true);
            }
        }
    }
    Some(false)
}

/// The `NodeCall` tag of `OrtresdUsagePlan.makeHandlers` (apps/server/src/ortresd).
const USAGE_SUMMARY_PLAN: &str = "usageSummaryPlan";
/// The plan only reads Node's registries.
const PLAN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// What a `server.getUsageSummary` answer reads besides its payload.
pub struct SummarySources {
    pub settings: std::sync::Arc<crate::agent_sessions::SettingsSource>,
    pub files: std::sync::Arc<ortres_fs::metadata::MetadataHost>,
    pub db: std::sync::Arc<crate::db::Store>,
    pub node: std::sync::Arc<crate::node_calls::NodeCalls>,
    pub state: std::sync::Arc<crate::usage_state::UsageState>,
}

/// Everything read off the host before Node is asked.
struct Prepared {
    settings: Value,
    instances: DriverInstances,
    host_id: String,
    desktop_host_scope: Option<String>,
}

/// Without Node nobody reads Muse, and the usage of the others is worth an answer. Cursor is
/// left to [`cursor_scans`].
fn leave_out_unread(instances: &mut DriverInstances) {
    if instances.muse_installed.replace(false) != Some(false) {
        instances.unread.push("muse");
    }
    instances.cursor_has_api_key = Some(false);
}

/// `CursorUsageAccounts.scan` for the accounts of `instances`.
async fn cursor_scans(
    payload: &Value,
    sources: &SummarySources,
    prepared: &Prepared,
    read_only: bool,
    reader: std::sync::Arc<dyn CursorAccountReader>,
) -> Option<Vec<ProviderUsageScan>> {
    let now_ms = now_millis()?;
    let server = &sources.files.server;
    let instances = prepared.instances.cursor.iter();
    let input = ScanInput {
        instances: instances
            .map(|instance| UsageInstanceInput {
                instance_id: instance.instance_id.clone(),
                environment: instance.environment.clone(),
            })
            .collect(),
        #[allow(clippy::cast_precision_loss)]
        window_start_ms: crate::usage_service::window_start_ms(payload)? as f64,
        retention_cutoff_ms: retention_cutoff(&prepared.settings, now_ms)?,
        await_refresh: payload.get("awaitRefresh") == Some(&Value::Bool(true)),
    };
    let state_dir = server.state_dir.to_str()?;
    let accounts = sources.state.cursor.get_or_init(|| {
        let secrets_dir = server.secrets_dir.clone();
        CursorUsageAccounts::make(
            state_dir.to_owned(),
            reader,
            std::sync::Arc::new(move |instance_id: &str| {
                unexpired_api_key(
                    &std::fs::read(cursor_sign_in_file(&secrets_dir, instance_id)).ok()?,
                )
            }),
        )
    });
    Some(if read_only {
        accounts.scan_read_only(&input, now_ms).await
    } else {
        accounts.scan(&input, now_ms).await
    })
}

fn add_local_usage_models(found: &mut HashSet<String>, models: &Value, key: &str) {
    for model in models.as_array().into_iter().flatten() {
        let Some(model) = model.get(key).and_then(Value::as_str) else {
            continue;
        };
        let key = model.trim().to_lowercase();
        if let Some((_, last)) = key.rsplit_once('/') {
            found.insert(last.to_owned());
        }
        found.insert(key);
    }
}

async fn resolve_muse_home(
    binary: &str,
    environment: &HashMap<String, String>,
    home: &str,
) -> Option<Option<String>> {
    if let Some(muse_home) = environment
        .get("MUSE_HOME")
        .map(|home| js_trim(home))
        .filter(|home| !home.is_empty())
    {
        return Some(Some(muse_home.to_owned()));
    }
    let mut command = tokio::process::Command::new(binary);
    command
        .args([
            "serve",
            "--disable-shell",
            "--disable-write",
            "--no-session-log",
        ])
        .env_clear()
        .env("MUSE_NO_AUTO_UPDATE", "1")
        .envs(
            environment
                .iter()
                .filter(|(name, _)| !name.eq_ignore_ascii_case("META_API_KEY")),
        )
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    if !home.is_empty() {
        command.current_dir(home);
    }
    let mut child = command.spawn().ok()?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "clientInfo": {"name": "t3_code", "title": "Ortres", "version": "1"},
                "capabilities": {"requestedCapabilities": []}
            }
        });
        let stdin = child.stdin.as_mut()?;
        stdin
            .write_all(format!("{request}\n").as_bytes())
            .await
            .ok()?;
        stdin.flush().await.ok()?;
        let stdout = child.stdout.take()?;
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(frame) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if frame.get("method").is_none() && frame.get("id").and_then(Value::as_i64) == Some(1) {
                let result = frame.get("result")?;
                if !result.is_object() {
                    return None;
                }
                let muse_home = result
                    .get("museHome")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if let Some(stdin) = child.stdin.as_mut() {
                    let _ = stdin
                        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"initialized\"}\n")
                        .await;
                    let _ = stdin.flush().await;
                }
                return Some(muse_home);
            }
        }
        None
    })
    .await
    .ok()??;
    let _ = child.kill().await;
    Some(result)
}

async fn resolve_muse_directories(instances: &mut DriverInstances, home: &str) {
    let mut directories = Vec::new();
    for (instance, binary) in &instances.muse {
        if let Some(Some(muse_home)) = resolve_muse_home(binary, &instance.environment, home).await
            && !js_trim(&muse_home).is_empty()
        {
            directories.push(ortres_paths::expand_home_path(
                "~/sessions",
                js_trim(&muse_home),
            ));
        }
    }
    if !directories.is_empty() {
        instances.muse_directories = directories;
        instances.unread.retain(|provider| *provider != "muse");
    }
}

async fn live_inference_models(settings: &Value) -> HashSet<String> {
    let servers: Map<String, Value> = match settings.get("inferenceServers") {
        Some(Value::Object(servers)) => servers.clone(),
        Some(Value::Array(servers)) => servers
            .iter()
            .filter_map(|server| Some((server["id"].as_str()?.to_owned(), server.clone())))
            .collect(),
        _ => return HashSet::new(),
    };
    let Ok(client) = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .build()
    else {
        return HashSet::new();
    };
    let mut found = HashSet::new();
    for server in servers.values().filter(|server| server["enabled"] == true) {
        let Some(base) = server
            .get("baseUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|base| !base.is_empty())
        else {
            continue;
        };
        let url = format!("{}/models", base.trim_end_matches('/'));
        let mut request = client.get(url);
        if let Some(key) = server
            .get("apiKey")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|key| !key.is_empty())
        {
            request = request.bearer_auth(key);
        }
        let Ok(response) = request.send().await else {
            continue;
        };
        if !response.status().is_success() {
            continue;
        }
        let Ok(body) = response.text().await else {
            continue;
        };
        let Some(list) = crate::inference::inference_server_registry::read_model_list(&body) else {
            continue;
        };
        add_local_usage_models(&mut found, &Value::Array(list.models), "id");
    }
    found
}

/// `collectLocalUsageModels` from what the CLI can see: settings and cached provider snapshots.
/// Live provider and inference-server model lists need a running server; usage reports call out
/// inference servers they could not include.
pub fn cached_local_models(settings: &Value, cache_dir: &Path) -> HashSet<String> {
    let servers: Map<String, Value> = match settings.get("inferenceServers") {
        Some(Value::Object(servers)) => servers.clone(),
        Some(Value::Array(servers)) => servers
            .iter()
            .filter_map(|server| Some((server["id"].as_str()?.to_owned(), server.clone())))
            .collect(),
        _ => Map::new(),
    };
    let mut found = HashSet::new();
    for server in servers.values().filter(|server| server["enabled"] == true) {
        add_local_usage_models(&mut found, &server["models"], "id");
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(cache_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    files.sort();
    for path in files {
        let Some(provider) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        else {
            continue;
        };
        if ortres_shared::server_settings::is_local_provider_instance(
            Some(&provider),
            Some(&servers),
        ) {
            add_local_usage_models(&mut found, &provider["models"], "slug");
        }
    }
    found
}

fn prepare(sources: &SummarySources) -> Option<Prepared> {
    prepare_with(sources, node_environment()?)
}

fn prepare_with(sources: &SummarySources, environment: HostEnvironment) -> Option<Prepared> {
    let settings = crate::server_settings::get_settings(
        &sources.settings.path,
        sources.settings.managed_policy,
        crate::server_settings::SettingsClient::default(),
    )?;
    prepare_from(sources, environment, settings)
}

fn prepare_from(
    sources: &SummarySources,
    environment: HostEnvironment,
    settings: Value,
) -> Option<Prepared> {
    let state_dir = &sources.files.server.state_dir;
    let host = Host {
        environment: &environment,
        home: &sources.files.home,
        secrets_dir: &sources.files.server.secrets_dir,
        windows: cfg!(windows),
    };
    let mut instances = driver_instances(&settings, &host)?;
    leave_out_unread(&mut instances);
    if instances.muse_installed != Some(false) || instances.cursor_has_api_key != Some(false) {
        return None;
    }
    Some(Prepared {
        host_id: host_id(
            &environment,
            state_dir.parent()?,
            &ortres_shared::host_process::hostname(),
        ),
        desktop_host_scope: lookup(&environment, "ORTRES_DESKTOP_HOST_SCOPE").map(str::to_string),
        settings,
        instances,
    })
}

fn now_millis() -> Option<f64> {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(since.as_millis() as f64)
}

/// `Date.now() - usageHistoryRetentionDays`, or 0 to keep everything.
fn retention_cutoff(settings: &Value, now_ms: f64) -> Option<f64> {
    match settings.get("usageHistoryRetentionDays") {
        Some(Value::String(text)) if text == "unlimited" => Some(0.0),
        days => {
            let days = match days {
                None => 92.0,
                Some(days) => days.as_f64()?,
            };
            Some((now_ms - days * 24.0 * 60.0 * 60.0 * 1000.0).max(0.0))
        }
    }
}

/// The summary and, when retention still is what it was scanned with, the cutoff to prune at.
fn scan(
    payload: &Value,
    sources: &SummarySources,
    prepared: &Prepared,
    local_models: &std::collections::HashSet<String>,
    started: std::time::Instant,
) -> Option<(Value, Option<f64>)> {
    let history = sources.db.open_separate();
    let state_dir = sources.files.server.state_dir.to_str()?;
    let cutoff = retention_cutoff(&prepared.settings, now_millis()?)?;
    let parts = crate::usage_service::scan_summary(
        &crate::usage_service::UsageScan {
            payload,
            settings: &prepared.settings,
            instances: &prepared.instances,
            desktop_host_scope: prepared.desktop_host_scope.as_deref(),
            home_directory: &sources.files.home,
            host_id: &prepared.host_id,
            local_models,
            state_dir,
            codex_history: history.as_ref().map(ortres_db::Database::connection),
            state: &sources.state,
            retention_cutoff_ms: cutoff,
        },
        &crate::usage_service::HostReads::default(),
    )?;
    let read_at = crate::iso::format(now_millis()?)?;
    let duration = u64::try_from(started.elapsed().as_millis()).ok()?;
    let summary = crate::usage_service::summary_json(
        payload,
        parts.buckets,
        parts.sources,
        parts.pricing,
        &read_at,
        duration,
    )?;
    let current = crate::server_settings::get_settings(
        &sources.settings.path,
        sources.settings.managed_policy,
        crate::server_settings::SettingsClient::default(),
    );
    let unchanged = current.is_some_and(|current| {
        current.get("usageHistoryRetentionDays")
            == prepared.settings.get("usageHistoryRetentionDays")
    });
    Some((summary, unchanged.then_some(cutoff)))
}

/// `server.getUsageSummary` for a payload `usage_summary::window_error` does not reject. Node is
/// asked through `usageSummaryPlan` for the local models its registries know. `None` hands back.
pub async fn answer(payload: Value, sources: SummarySources) -> Option<Value> {
    let started = std::time::Instant::now();
    let sources = std::sync::Arc::new(sources);
    let mut prepared = {
        let sources = sources.clone();
        tokio::task::spawn_blocking(move || prepare(&sources))
            .await
            .ok()??
    };
    prepared.instances.cursor_scans = cursor_scans(
        &payload,
        &sources,
        &prepared,
        false,
        std::sync::Arc::new(CursorAccountUsageReader::default()),
    )
    .await?;
    resolve_muse_directories(&mut prepared.instances, &sources.files.home).await;
    let plan = sources
        .node
        .call(USAGE_SUMMARY_PLAN, payload.clone(), PLAN_TIMEOUT)
        .await
        .ok()?;
    let local_models = plan
        .get("localModels")?
        .as_array()?
        .iter()
        .map(|model| model.as_str().map(str::to_string))
        .collect::<Option<std::collections::HashSet<String>>>()?;
    let (answered, answer) = tokio::sync::oneshot::channel();
    // Not cancelled with the request: a finished scan warms the cache and saves it, after the
    // answer has left.
    tokio::task::spawn_blocking(move || {
        let Some((summary, cutoff)) = scan(&payload, &sources, &prepared, &local_models, started)
        else {
            return;
        };
        let state_dir = &sources.files.server.state_dir;
        if let Some(cutoff) = cutoff {
            sources.state.saved(state_dir).prune(cutoff);
        }
        let _ = answered.send(summary);
        sources.state.persist(state_dir);
    });
    answer.await.ok()
}

/// `server.getUsageSummary` from the local history alone, without Node or a running server.
/// Reads the same scan as the Usage page, with no local-model registry and no persisted state.
pub async fn local_answer(
    payload: Value,
    sources: SummarySources,
    environment: HostEnvironment,
) -> Option<Value> {
    local_answer_with_reader(
        payload,
        sources,
        environment,
        std::sync::Arc::new(CursorAccountUsageReader::default()),
    )
    .await
}

pub async fn local_answer_with_reader(
    payload: Value,
    sources: SummarySources,
    environment: HostEnvironment,
    reader: std::sync::Arc<dyn CursorAccountReader>,
) -> Option<Value> {
    let started = std::time::Instant::now();
    let sources = std::sync::Arc::new(sources);
    let mut prepared = {
        let sources = sources.clone();
        tokio::task::spawn_blocking(move || {
            let settings = crate::server_settings::get_settings(
                &sources.settings.path,
                sources.settings.managed_policy,
                crate::server_settings::SettingsClient::default(),
            )
            .or_else(|| {
                let secrets_dir = sources.settings.path.parent()?.join("secrets");
                crate::server_settings::answer_from_file(
                    r#"{"projectSettingsFolded":true}"#,
                    &secrets_dir,
                    crate::server_settings::SettingsClient::default(),
                )
            })?;
            prepare_from(&sources, environment, settings)
        })
        .await
        .ok()??
    };
    prepared.instances.cursor_scans =
        cursor_scans(&payload, &sources, &prepared, true, reader).await?;
    resolve_muse_directories(&mut prepared.instances, &sources.files.home).await;
    let cache_dir = sources
        .files
        .server
        .state_dir
        .parent()
        .map(|parent| parent.join("caches"))
        .unwrap_or_default();
    let mut local_models = cached_local_models(&prepared.settings, &cache_dir);
    local_models.extend(live_inference_models(&prepared.settings).await);
    let (answered, answer) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || {
        let Some((summary, _)) = scan(&payload, &sources, &prepared, &local_models, started) else {
            return;
        };
        let _ = answered.send(summary);
    });
    answer.await.ok()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    use serde_json::json;

    fn host_with<'a>(
        environment: &'a HostEnvironment,
        home: &'a str,
        secrets: &'a Path,
        windows: bool,
    ) -> Host<'a> {
        Host {
            environment,
            home,
            secrets_dir: secrets,
            windows,
        }
    }

    #[test]
    fn decodes_configs_as_node_does() {
        let fields = CLAUDE_FIELDS;
        let decoded = decode(Some(&json!({"homePath": "  ~/c  ", "other": 1})), fields)
            .unwrap()
            .unwrap();
        assert_eq!(decoded["homePath"], "~/c");
        // A wrong type fails Node's decode, so the reader sees no config.
        assert_eq!(decode(Some(&json!({"enabled": "yes"})), fields), Ok(None));
        assert_eq!(
            decode(Some(&json!({"autoCompactWindow": "99999"})), fields),
            Ok(None)
        );
        assert!(
            decode(Some(&json!({"autoCompactWindow": " 300000 "})), fields)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            decode(Some(&json!({"idleCompaction": "never"})), fields),
            Ok(None)
        );
        assert!(
            decode(Some(&json!({"customModels": ["a"]})), fields)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            decode(Some(&json!({"customModels": [{"slug": "a"}]})), fields),
            Err(())
        );
        assert_eq!(decode(Some(&json!("text")), fields), Ok(None));
        assert!(decode(None, fields).unwrap().unwrap().is_empty());
    }

    #[test]
    fn the_desktop_runtime_is_not_passed_on_to_what_providers_start() {
        let list = vec![
            (
                "ORTRES_FALLBACK_NODE_PATH".into(),
                Some("/app/Ortres".into()),
            ),
            ("PATH".into(), Some("/bin".into())),
        ];
        let read = as_node_reads(list);
        assert!(read.iter().any(|(name, _)| name == "PATH"));
        assert!(
            !read
                .iter()
                .any(|(name, _)| name.ends_with("FALLBACK_NODE_PATH"))
        );
    }

    #[test]
    fn builds_instances_with_defaults_last_and_merged_environments() {
        let dir = tempfile::tempdir().unwrap();
        let environment: HostEnvironment = vec![
            ("PATH".into(), String::new()),
            ("Codex_Home".into(), "/h".into()),
        ];
        let settings = json!({"providerInstances": {
            "work": {"driver": "claudeAgent", "enabled": true, "config": {"homePath": " /w "},
                     "environment": [{"name": "CLAUDE_CONFIG_DIR", "value": "~/x", "sensitive": false}]},
            "cx": {"driver": "codex", "enabled": true, "config": {"setupMode": "managed", "homePath": "/c"}},
            "p": {"driver": "pi", "enabled": true, "config": {"launchArgs": " --x "}},
            "k": {"driver": "acpRegistry", "config": {"source": "local", "commandPath": "C:\\b\\Kilo.exe"}}
        }});
        let host = host_with(&environment, "/home/u", dir.path(), false);
        let instances = driver_instances(&settings, &host).unwrap();
        assert_eq!(instances.claude.len(), 2);
        assert_eq!(instances.claude[0].0.instance_id, "work");
        assert_eq!(instances.claude[0].1.as_deref(), Some("/w"));
        assert_eq!(
            instances.claude[0].0.env("CLAUDE_CONFIG_DIR"),
            Some(ortres_paths::expand_home_path("~/x", "/home/u").as_str())
        );
        assert_eq!(instances.claude[1].0.instance_id, "claudeAgent");
        assert_eq!(instances.claude[1].1.as_deref(), Some(""));
        assert_eq!(instances.codex[0].1.as_ref().unwrap().setup_mode, "managed");
        assert_eq!(instances.pi[0].1.as_deref(), Some("--x"));
        assert_eq!(instances.kilo[1].instance_id, "acpRegistry");
        assert_eq!(instances.muse_installed, Some(false));
        assert_eq!(instances.cursor_has_api_key, Some(false));
        // `process.env` reads names without regard to case on Windows.
        let host = host_with(&environment, "/home/u", dir.path(), true);
        let codex = json!({"providerInstances": {"codex": {"driver": "codex", "enabled": true}}});
        let instances = driver_instances(&codex, &host).unwrap();
        assert_eq!(instances.codex[0].0.env("CODEX_HOME"), Some("/h"));
    }

    #[test]
    fn leaves_out_only_the_providers_it_cannot_read() {
        for (muse, cursor, unread) in [
            (Some(false), Some(false), &[][..]),
            (Some(true), Some(false), &["muse"][..]),
            (None, Some(true), &["muse"][..]),
        ] {
            let mut instances = DriverInstances {
                muse_installed: muse,
                cursor_has_api_key: cursor,
                ..DriverInstances::default()
            };
            leave_out_unread(&mut instances);
            assert_eq!(instances.unread, unread);
            assert_eq!(instances.muse_installed, Some(false));
            assert_eq!(instances.cursor_has_api_key, Some(false));
        }
    }

    #[test]
    fn lists_only_drivers_with_an_instance_turned_on() {
        let dir = tempfile::tempdir().unwrap();
        let environment: HostEnvironment = vec![("PATH".into(), String::new())];
        let host = host_with(&environment, "/home/u", dir.path(), false);
        let none = driver_instances(&json!({}), &host).unwrap();
        assert!(none.claude.is_empty() && none.codex.is_empty() && none.kilo.is_empty());
        for (instance, connected) in [
            (json!({"driver": "claudeAgent"}), false),
            (json!({"driver": "claudeAgent", "enabled": false}), false),
            (
                json!({"driver": "claudeAgent", "enabled": true, "config": {"enabled": false}}),
                false,
            ),
            (
                json!({"driver": "claudeAgent", "config": {"enabled": true}}),
                true,
            ),
            (json!({"driver": "claudeAgent", "enabled": true}), true),
        ] {
            let settings = json!({"providerInstances": {"a": instance}});
            let instances = driver_instances(&settings, &host).unwrap();
            assert_eq!(!instances.claude.is_empty(), connected, "{settings}");
        }
        for (config, connected) in [
            (json!({"agentId": "kilo"}), true),
            (json!({"agentId": "devin"}), false),
            (
                json!({"source": "local", "agentId": "kilo", "commandPath": "/bin/hermes"}),
                false,
            ),
            (
                json!({"source": "local", "commandPath": "/bin/kilocode"}),
                true,
            ),
        ] {
            let settings =
                json!({"providerInstances": {"a": {"driver": "acpRegistry", "config": config}}});
            let instances = driver_instances(&settings, &host).unwrap();
            assert_eq!(!instances.kilo.is_empty(), connected, "{settings}");
        }
        let projects = json!({"projectSettingsOverrides": {"p": {"providerInstances": {"a": {"enabled": true}}}}});
        assert!(driver_instances(&projects, &host).is_none());
    }

    #[test]
    fn counts_instances_a_project_turned_on_without_node() {
        let dir = tempfile::tempdir().unwrap();
        let environment: HostEnvironment = vec![("PATH".into(), String::new())];
        let host = host_with(&environment, "/home/u", dir.path(), false);
        let of = |instances: Value, projects: Value| {
            let settings = json!({
                "providerInstances": instances,
                "projectSettingsOverrides": {"p": {}, "q": {"providerInstances": projects}},
            });
            driver_instances_for(&settings, &host, true).unwrap()
        };
        let off =
            json!({"work": {"driver": "grok", "enabled": false, "config": {"enabled": false}}});
        assert!(
            of(off.clone(), json!({"work": {"enabled": false}}))
                .grok
                .is_empty()
        );
        assert!(
            of(off.clone(), json!({"other": {"enabled": true}}))
                .grok
                .is_empty()
        );
        let on = of(off, json!({"work": {"enabled": true}})).grok;
        let ids: Vec<_> = on.iter().map(|on| on.instance_id.as_str()).collect();
        assert_eq!(ids, ["work", "grok"]);
        // The default instance needs no entry of its own.
        let on = of(
            json!({}),
            json!({"cursor": {"enabled": true}, "acpRegistry": {"enabled": true}}),
        );
        assert_eq!(on.cursor.len(), 1);
        assert!(on.kilo.is_empty() && on.grok.is_empty());
    }

    #[test]
    fn reads_an_unexpired_cursor_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let file = cursor_sign_in_file(dir.path(), "cursor");
        let stored = |expires: f64| {
            json!({"version": 1, "backendUrl": "https://example.test", "apiKey": "k",
                   "createdAtMs": 1, "apiKeyExpiresAtMs": expires})
            .to_string()
        };
        std::fs::write(&file, stored(4_102_444_800_000.0)).unwrap();
        let read = || unexpired_api_key(&std::fs::read(&file).unwrap());
        assert_eq!(read().as_deref(), Some("k"));
        std::fs::write(&file, stored(1.0)).unwrap();
        assert_eq!(read(), None);
    }

    #[test]
    fn hands_back_secrets_numeric_ids_and_unchecked_models() {
        let dir = tempfile::tempdir().unwrap();
        let environment: HostEnvironment = vec![("PATH".into(), String::new())];
        let host = host_with(&environment, "/home/u", dir.path(), false);
        for settings in [
            json!({"providerInstances": {"a": {"driver": "grok", "enabled": true,
                "environment": [{"name": "X", "value": "", "sensitive": true, "valueRedacted": true}]}}}),
            json!({"providerInstances": {"1": {"driver": "grok"}}}),
            json!({"providerInstances": {"a": {"driver": "muse", "enabled": true,
                "config": {"customModels": [{"slug": "m"}]}}}}),
        ] {
            assert!(driver_instances(&settings, &host).is_none(), "{settings}");
            assert!(
                driver_instances_for(&settings, &host, true).is_some(),
                "{settings}"
            );
        }
    }

    #[test]
    fn a_secret_counts_as_unset_without_node() {
        let environment: HostEnvironment = vec![
            ("GROK_HOME".into(), "/inherited".into()),
            ("KEPT".into(), "1".into()),
        ];
        let host = host_with(&environment, "/home/u", Path::new("/none"), false);
        let variables = vec![json!({
            "name": "GROK_HOME", "value": "", "sensitive": true, "valueRedacted": true
        })];
        assert_eq!(merged_environment_for(Some(&variables), &host, false), None);
        let merged = merged_environment_for(Some(&variables), &host, true).unwrap();
        assert_eq!(merged, HashMap::from([("KEPT".into(), "1".into())]));
    }

    #[test]
    fn finds_cursor_keys_by_environment_or_stored_sign_in() {
        let settings =
            json!({"providerInstances": {"cursor": {"driver": "cursor", "enabled": true}}});
        let dir = tempfile::tempdir().unwrap();
        let environment: HostEnvironment = vec![("CURSOR_API_KEY".into(), " k ".into())];
        let host = host_with(&environment, "/home/u", dir.path(), false);
        let instances = driver_instances(&settings, &host).unwrap();
        assert_eq!(instances.cursor_has_api_key, Some(true));

        let environment: HostEnvironment = vec![("CURSOR_API_KEY".into(), " ".into())];
        let host = host_with(&environment, "/home/u", dir.path(), false);
        assert_eq!(
            driver_instances(&settings, &host)
                .unwrap()
                .cursor_has_api_key,
            Some(false)
        );
        // sha256("6:cursorcursor"), as `ProviderCredentialStore.make` names it.
        let hash = hex::encode(Sha256::digest(b"6:cursorcursor"));
        std::fs::write(dir.path().join(format!("provider-auth-{hash}.bin")), b"x").unwrap();
        assert_eq!(
            driver_instances(&settings, &host)
                .unwrap()
                .cursor_has_api_key,
            Some(true)
        );
    }

    #[test]
    fn muse_counts_as_installed_when_any_candidate_exists() {
        let bin = tempfile::tempdir().unwrap();
        let path = bin.path().to_str().unwrap().to_string();
        let windows = cfg!(windows);
        let environment: HashMap<String, String> = [("PATH".to_string(), path.clone())].into();
        assert_eq!(
            may_resolve_executable("muse", &environment, windows),
            Some(false)
        );
        let name = if windows { "muse.EXE" } else { "muse" };
        std::fs::write(bin.path().join(name), b"").unwrap();
        assert_eq!(
            may_resolve_executable("muse", &environment, windows),
            Some(true)
        );
        // An explicit path is tested as is; a relative one depends on the working directory.
        let explicit = bin.path().join("muse").to_str().unwrap().to_string();
        assert_eq!(
            may_resolve_executable(&explicit, &environment, windows),
            Some(true)
        );
        assert_eq!(
            may_resolve_executable("./muse", &environment, windows),
            None
        );
        if !windows {
            let environment: HashMap<String, String> =
                [("PATH".to_string(), format!("/x::{path}"))].into();
            assert_eq!(may_resolve_executable("muse", &environment, false), None);
        }
    }

    #[test]
    fn reads_path_extensions_and_candidates_like_node() {
        assert_eq!(
            windows_path_extensions(Some(" exe ;.Cmd;;.EXE")),
            vec![".EXE".to_string(), ".CMD".to_string()]
        );
        assert_eq!(windows_path_extensions(Some("")).len(), 4);
        let extensions = windows_path_extensions(None);
        assert_eq!(
            command_candidates("muse", &extensions, true),
            vec!["muse.COM", "muse.EXE", "muse.BAT", "muse.CMD"]
        );
        assert_eq!(
            command_candidates("muse.exe", &extensions, true),
            vec!["muse.exe"]
        );
    }

    #[test]
    fn makes_the_host_id_once_and_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("new");
        let file = base.join("usage-host-id");
        let none: HostEnvironment = Vec::new();
        assert_eq!(host_id(&none, &base, "first"), "first");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "first\n");
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), 1);
        assert_eq!(host_id(&none, &base, "renamed"), "first");
        write_host_id(&base, &file, "other").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "first\n");

        std::fs::write(&file, "  box\n").unwrap();
        assert_eq!(host_id(&none, &base, "renamed"), "box");
        std::fs::write(&file, " \n").unwrap();
        assert_eq!(host_id(&none, &base, "renamed"), "renamed");
        let explicit: HostEnvironment = vec![("ORTRES_HOST_ID".into(), " id ".into())];
        assert_eq!(host_id(&explicit, &base, "renamed"), "id");
    }

    #[tokio::test]
    async fn local_scan_fixture_reads_muse_cursor_and_inference_models_without_writing() {
        use ortres_fs::metadata::{MetadataHost, ServerDirs};
        use ortres_provider::provider_cursor::server_account_cache::CursorCredentialSource;
        use ortres_provider::provider_cursor::server_cursor_account_reader::{
            CursorAccountReadFuture, CursorAccountReader, CursorAccountUsageReadResult,
        };
        use ortres_provider::usage_record::{
            UsageProviderKind, UsageRecord, UsageSpeed, UsageTokenTotals,
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        struct Reader(f64);

        impl CursorAccountReader for Reader {
            fn read<'a>(
                &'a self,
                _credential: &'a CursorCredentialSource,
                _since_ms: f64,
                _until_ms: f64,
            ) -> CursorAccountReadFuture<'a> {
                Box::pin(async move {
                    CursorAccountUsageReadResult {
                        account_key: Some("cursor-account".to_string()),
                        records: vec![UsageRecord {
                            provider: UsageProviderKind::Cursor,
                            timestamp_ms: self.0,
                            model: "cursor-model".to_string(),
                            rate_model: None,
                            session_id: "cursor-session".to_string(),
                            totals: UsageTokenTotals {
                                uncached_input_tokens: 30,
                                cached_input_tokens: 0,
                                cache_creation_tokens: 0,
                                output_tokens: 20,
                                reasoning_tokens: 0,
                            },
                            cache_creation_1h_tokens: None,
                            reported_cost_usd: None,
                            speed: UsageSpeed::Standard,
                            unresolved_service_tier_turn_id: None,
                            dedupe_key: None,
                        }],
                        missing: false,
                        error: None,
                    }
                })
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buffer = [0_u8; 2048];
                let _ = stream.read(&mut buffer).await;
                let body = r#"{"data":[{"id":"local-model","owned_by":"llama"}]}"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });

        let scenario: Value = serde_json::from_str(include_str!(
            "../../../fixtures/golden/usage.claudeSummary/scenario.json"
        ))
        .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let muse_home = root.join("muse");
        let sessions = muse_home.join("sessions").join("session-1");
        std::fs::create_dir_all(&sessions).unwrap();
        let stamp_ms = crate::iso::parse("2026-07-31T12:00:00.000Z").unwrap();
        let muse_line = json!({
            "schema_version": 1,
            "payload_schema_version": 1,
            "record_type": "event",
            "payload_type": "runtime.session",
            "id": "muse-record-1",
            "recorded_at": stamp_ms * 1000,
            "stream": {"kind": "session", "id": "muse-session"},
            "payload": {
                "event": {
                    "kind": "model_completed",
                    "model": "local-model",
                    "usage": {
                        "input_tokens": 100,
                        "output_tokens": 50,
                        "reasoning_tokens": 0
                    }
                }
            }
        })
        .to_string();
        std::fs::write(sessions.join("session.jsonl"), format!("{muse_line}\n")).unwrap();
        let base = root.join("base");
        let state_dir = base.join("userdata");
        std::fs::create_dir_all(&state_dir).unwrap();
        let settings = json!({
            "projectSettingsFolded": true,
            "providerInstances": {
                "muse": {
                    "driver": "muse",
                    "enabled": true,
                    "config": {"binaryPath": std::env::current_exe().unwrap().to_str().unwrap()}
                },
                "cursor": {"driver": "cursor", "enabled": true, "config": {}}
            },
            "inferenceServers": {
                "local": {
                    "enabled": true,
                    "baseUrl": format!("http://{address}/v1")
                }
            }
        });
        std::fs::write(state_dir.join("settings.json"), settings.to_string()).unwrap();
        std::fs::write(
            state_dir.join("usage-model-rates.json"),
            json!({
                "fetchedAtMs": scenario["ratesFetchedAtMs"],
                "document": scenario["rates"],
            })
            .to_string(),
        )
        .unwrap();
        assert!(
            live_inference_models(&settings)
                .await
                .contains("local-model")
        );

        let home_text = home.to_str().unwrap().to_owned();
        let environment: HostEnvironment = vec![
            ("HOME".to_owned(), home_text.clone()),
            ("USERPROFILE".to_owned(), home_text.clone()),
            ("ORTRES_HOME".to_owned(), base.to_str().unwrap().to_owned()),
            ("ORTRES_HOST_ID".to_owned(), "fixture-host".to_owned()),
            (
                "MUSE_HOME".to_owned(),
                muse_home.to_str().unwrap().to_owned(),
            ),
            ("CURSOR_API_KEY".to_owned(), "cursor-key".to_owned()),
            ("PATH".to_owned(), String::new()),
        ];
        let sources = SummarySources {
            settings: std::sync::Arc::new(crate::agent_sessions::SettingsSource {
                path: state_dir.join("settings.json"),
                managed_policy: false,
            }),
            files: std::sync::Arc::new(MetadataHost {
                home: home_text,
                server: ServerDirs {
                    state_dir: state_dir.clone(),
                    secrets_dir: state_dir.join("secrets"),
                    mtls_dir: state_dir.join("mtls"),
                },
            }),
            db: std::sync::Arc::new(crate::db::Store::new(
                state_dir.join("statev2.sqlite"),
                ortres_store::migrations::LATEST_MIGRATION_ID,
            )),
            node: std::sync::Arc::new(crate::node_calls::NodeCalls::default()),
            state: std::sync::Arc::new(crate::usage_state::UsageState::default()),
        };
        let payload = json!({
            "sinceDay": "2026-07-30",
            "untilDay": "2026-08-01",
            "timeZone": "UTC"
        });
        let summary = local_answer_with_reader(
            payload,
            sources,
            environment,
            std::sync::Arc::new(Reader(stamp_ms as f64 + 3_600_000.0)),
        )
        .await
        .unwrap();
        let buckets = summary["buckets"].as_array().unwrap();
        let muse = buckets
            .iter()
            .find(|bucket| bucket["provider"] == "muse")
            .expect("muse bucket");
        assert_eq!(
            [
                "uncachedInputTokens",
                "cachedInputTokens",
                "cacheCreationTokens",
                "outputTokens"
            ]
            .map(|key| muse["totals"][key].as_u64().unwrap())
            .into_iter()
            .sum::<u64>(),
            150
        );
        assert_eq!(muse["model"], json!("local-model"));
        let cursor = buckets
            .iter()
            .find(|bucket| bucket["provider"] == "cursor")
            .expect("cursor bucket");
        assert_eq!(
            [
                "uncachedInputTokens",
                "cachedInputTokens",
                "cacheCreationTokens",
                "outputTokens"
            ]
            .map(|key| cursor["totals"][key].as_u64().unwrap())
            .into_iter()
            .sum::<u64>(),
            50
        );
        assert!(
            !summary["sources"]
                .as_array()
                .unwrap()
                .iter()
                .any(|source| source["fingerprint"]["provider"] == "muse"
                    && source["status"] == "failed")
        );
        assert!(
            !state_dir
                .join("usage-cursor-account-cache-v2.json")
                .exists()
        );
        server.abort();
    }
}
