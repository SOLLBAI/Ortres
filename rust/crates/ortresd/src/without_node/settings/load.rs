//! `loadSettingsFromDisk`: the file, with what older servers kept elsewhere or in another form
//! moved into it. A stop at any point leaves what the next load needs to do it again.

use std::collections::HashSet;

use ortres_shared::server_settings::resolve_provider_instance_enabled;
use ortres_shared::server_settings_pick_override_keys::{
    normalize_idle_compaction, normalize_legacy_project_overrides,
};
use serde_json::{Map, Value, json};

use super::home::{Home, ProjectRow};
use super::{SettingsError, write};
use crate::auth_utils::base64_url_encode;
use crate::lenient_json::parse_lenient_json;
use crate::policy::managed_policy::ManagedPolicy;
use crate::server_settings::SECRET_REDACTED;
use crate::server_settings_codec::{
    decode_model_selection_json, decode_project_scripts_json, default_server_settings,
    is_instance_id, server_settings_fields,
};
use crate::server_update_settings::plan::{decode_file, fold_instances};
use crate::settings_secrets::{
    SecretValue, SettingsSecret, SettingsSecretKind, map_settings_secrets,
};
use crate::source_control::source_control_host_secrets::{
    SourceControlHostSecretSlot, read_secret_field_values, source_control_host_secret_name,
};

pub const BROKEN: &str = "the file does not hold valid settings";

pub struct Loaded {
    pub settings: Value,
    /// These are stand-ins: the file is there, but cannot be read as settings.
    pub broken: bool,
    /// What the user or a later version put in the file. Every write keeps it.
    pub unknown: Map<String, Value>,
}

const LEGACY_KEYS: [&str; 3] = ["providers", "bitbucket", "github"];

/// What the settings no longer hold.
#[derive(Default)]
struct Legacy {
    providers: Option<Map<String, Value>>,
    bitbucket: Option<Map<String, Value>>,
    github: Option<Map<String, Value>>,
}

impl Legacy {
    fn read(file: &Value) -> Option<Self> {
        let field = |name: &str| match file.get(name) {
            None => Some(None),
            Some(Value::Object(fields)) => Some(Some(fields.clone())),
            Some(_) => None,
        };
        Some(Self {
            providers: field("providers")?,
            bitbucket: field("bitbucket")?,
            github: field("github")?,
        })
    }
}

/// The settings of a file, what is legacy in it and what is not known. No settings when the first
/// two cannot be read.
fn read(
    bytes: &[u8],
    policy: Option<&ManagedPolicy>,
) -> (Option<Value>, Legacy, Map<String, Value>) {
    let text = String::from_utf8_lossy(bytes);
    let Some(mut file) = parse_lenient_json(text.strip_prefix('\u{feff}').unwrap_or(&text)) else {
        return (None, Legacy::default(), Map::new());
    };
    let Some(legacy) = Legacy::read(&file) else {
        return (None, Legacy::default(), Map::new());
    };
    let unknown = unknown_keys(&file);
    if let Some(policy) = policy {
        file = policy.settings.with_defaults(&file);
    }
    (decode_file(file), legacy, unknown)
}

fn unknown_keys(file: &Value) -> Map<String, Value> {
    let known = |key: &str| {
        LEGACY_KEYS.contains(&key) || server_settings_fields().iter().any(|it| it.name == key)
    };
    file.as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| !known(key))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// The file may hold choices that cannot be read any more, so opt-in behaviour stays off.
fn stand_ins(policy: Option<&ManagedPolicy>) -> Map<String, Value> {
    let mut settings = base_defaults(policy);
    for (key, value) in [
        ("continueThreadsAfterServerUpdate", json!(false)),
        ("usageHistoryRetentionDays", json!("unlimited")),
        ("requireConnectDeviceApproval", json!(true)),
        ("enablePreviewTunnel", json!(false)),
        ("enableAgentBrowserAccess", json!(false)),
        ("defaultRuntimeMode", json!("approval-required")),
    ] {
        settings.insert(key.to_owned(), value);
    }
    settings
}

fn base_defaults(policy: Option<&ManagedPolicy>) -> Map<String, Value> {
    policy
        .and_then(|policy| policy.settings.defaults.as_object().cloned())
        .unwrap_or_else(defaults)
}

fn defaults() -> Map<String, Value> {
    let mut settings = default_server_settings()
        .as_object()
        .cloned()
        .unwrap_or_default();
    normalize_idle_compaction(&mut settings);
    settings
}

pub fn load_with_policy(
    home: &dyn Home,
    policy: Option<&ManagedPolicy>,
) -> Result<Loaded, SettingsError> {
    let file = home
        .read_file()
        .map_err(|error| SettingsError::new("read-file", error.to_string()))?;
    let (decoded, legacy, unknown) = file.map_or_else(
        || {
            (
                Some(Value::Object(base_defaults(policy))),
                Legacy::default(),
                Map::new(),
            )
        },
        |bytes| read(&bytes, policy),
    );
    let (mut settings, broken) = match decoded {
        Some(Value::Object(settings)) => (settings, false),
        _ => (stand_ins(policy), true),
    };
    let used = home
        .used_providers()
        .map_err(|error| SettingsError::new("read-provider-history", error.to_string()))?;
    if let Some(providers) = &legacy.providers {
        move_providers(&mut settings, providers, &used);
    }
    fold_instances(&mut settings);
    if broken {
        // The file stays as it is for the user to repair.
        tracing::warn!("{BROKEN}; the defaults apply");
        return Ok(Loaded {
            settings: Value::Object(settings),
            broken,
            unknown,
        });
    }

    let mut changed = legacy.providers.is_some();
    if settings.get("projectSettingsFolded") != Some(&Value::Bool(true)) {
        let rows = home
            .projects()
            .map_err(|error| SettingsError::new("read-project-settings", error.to_string()))?;
        changed |= fold_projects(&mut settings, &rows);
    }
    let mut old_secrets = Vec::new();
    if legacy.bitbucket.is_some() || legacy.github.is_some() {
        let (hosts, moves) = source_control_hosts(&settings, &legacy);
        // The older names go once the new file is there; a copy that fails is tried again next time.
        let mut copied = true;
        for secret in &moves {
            copied &= copy_secret(home, secret);
        }
        if copied {
            settings.insert("sourceControlHosts".to_owned(), Value::Object(hosts));
            old_secrets = moves;
            changed = true;
        }
    }
    let mut settings = Value::Object(settings);
    if let Some(moved) = move_inline_secrets(home, &settings) {
        settings = moved;
        changed = true;
    }
    if changed {
        write(home, &settings, &unknown)?;
        for SecretMove { from, .. } in old_secrets {
            // It is only left over.
            let _ = home.remove(&from);
        }
    }
    Ok(Loaded {
        settings,
        broken,
        unknown,
    })
}

const ONCE_ON_BY_DEFAULT: [&str; 3] = ["cursor", "grok", "opencode"];

/// `migrateLegacyProviderSettings`.
fn move_providers(
    settings: &mut Map<String, Value>,
    providers: &Map<String, Value>,
    used: &[(String, Option<String>)],
) {
    let Some(Value::Object(instances)) = settings.get_mut("providerInstances") else {
        return;
    };
    for (id, instance) in instances.iter_mut() {
        let once_on = instance["driver"]
            .as_str()
            .is_some_and(|driver| ONCE_ON_BY_DEFAULT.contains(&driver));
        let was_used = used
            .iter()
            .any(|(driver, instance)| instance.as_ref().unwrap_or(driver) == id);
        if let Some(instance) = instance.as_object_mut()
            && once_on
            && was_used
            && !instance.contains_key("enabled")
        {
            instance.insert("enabled".to_owned(), Value::Bool(true));
        }
    }

    let empty = Value::Object(Map::new());
    let missing = ONCE_ON_BY_DEFAULT
        .into_iter()
        .filter(|driver| !providers.contains_key(*driver))
        .map(|driver| (driver, &empty));
    let providers = providers.iter().map(|(driver, old)| (driver.as_str(), old));
    for (driver, old) in providers.chain(missing) {
        let Value::Object(old) = old else { continue };
        if !is_instance_id(driver) || instances.contains_key(driver) {
            continue;
        }
        let mut config = old.clone();
        let was_used =
            ONCE_ON_BY_DEFAULT.contains(&driver) && used.iter().any(|(used, _)| used == driver);
        let enabled = config
            .shift_remove("enabled")
            .and_then(|enabled| enabled.as_bool())
            .or(was_used.then_some(true));
        // Codex and Claude were on by default once, so a flag of theirs is a choice of the user.
        let says_nothing = enabled.is_none_or(|enabled| {
            let default = json!({ "driver": driver, "config": {} });
            enabled == resolve_provider_instance_enabled(&default)
                && !matches!(driver, "codex" | "claudeAgent")
        });
        if config.is_empty() && says_nothing {
            continue;
        }
        let mut instance = Map::new();
        instance.insert("driver".to_owned(), driver.into());
        if let Some(enabled) = enabled {
            instance.insert("enabled".to_owned(), enabled.into());
        }
        instance.insert("config".to_owned(), config.into());
        instances.insert(driver.to_owned(), instance.into());
    }
}

/// `foldLegacyProjectSettings`: whether there was anything to fold. `projectSettingsFolded` then
/// keeps a restart from undoing what the user resets later.
fn fold_projects(settings: &mut Map<String, Value>, rows: &[ProjectRow]) -> bool {
    let older = |key: &str| {
        let overrides = settings.get(key).and_then(Value::as_object);
        overrides.cloned().unwrap_or_default()
    };
    let browser = older("projectAgentBrowserAccessOverrides");
    let auto_pull = older("projectAutoPullOverrides");
    let scripts = older("projectScriptOverrides");
    if rows.is_empty() && browser.is_empty() && auto_pull.is_empty() && scripts.is_empty() {
        return false;
    }
    let mut projects = older("projectSettingsOverrides");
    let mut set = |project: &str, key: &str, value: Value| {
        let project = projects
            .entry(project)
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(project) = project.as_object_mut()
            && !project.contains_key(key)
        {
            project.insert(key.to_owned(), value);
        }
    };
    for (project, value) in browser {
        set(&project, "enableAgentBrowserAccess", value);
    }
    for (project, value) in auto_pull {
        set(&project, "defaultAutoPull", value);
    }
    // A stored null goes back to the defaults, so the scripts of the project must not return.
    let mut reset = HashSet::new();
    for (project, value) in scripts {
        if value.is_null() {
            reset.insert(project);
        } else {
            set(&project, "defaultProjectScripts", value);
        }
    }
    for row in rows {
        let project = &row.project_id;
        let model = row.default_model_selection.as_deref().unwrap_or("null");
        let model = decode_model_selection_json(model);
        if !model.is_null() {
            set(project, "defaultModelSelection", model);
        }
        if let Some(mode @ ("local" | "worktree")) = row.default_thread_env_mode.as_deref() {
            set(project, "defaultThreadEnvMode", mode.into());
        }
        if row.auto_pull == 1 {
            set(project, "defaultAutoPull", true.into());
        }
        let scripts = decode_project_scripts_json(&row.scripts);
        if !scripts.is_empty() && !reset.contains(project) {
            set(project, "defaultProjectScripts", scripts.into());
        }
    }
    projects.retain(|_, project| {
        project
            .as_object()
            .is_some_and(|project| !project.is_empty())
    });
    settings.insert("projectSettingsOverrides".to_owned(), projects.into());
    settings.insert("projectSettingsFolded".to_owned(), true.into());
    normalize_legacy_project_overrides(settings);
    true
}

struct SecretMove {
    from: String,
    to: String,
}

/// `migrateLegacySourceControlSettings`: the hosts with the older fields among them, and the
/// secrets that get another name.
fn source_control_hosts(
    settings: &Map<String, Value>,
    legacy: &Legacy,
) -> (Map<String, Value>, Vec<SecretMove>) {
    let hosts = settings
        .get("sourceControlHosts")
        .and_then(Value::as_object);
    let mut hosts = hosts.cloned().unwrap_or_default();
    let mut moves = Vec::new();
    let new_name = |kind: &str, field: &str, server_host: Option<String>| {
        source_control_host_secret_name(&SourceControlHostSecretSlot {
            kind: kind.to_owned(),
            field: field.to_owned(),
            server_host,
        })
    };
    if let Some(bitbucket) = &legacy.bitbucket
        && !hosts.contains_key("bitbucket")
    {
        for (field, from) in [
            ("accessToken", "bitbucket-access-token"),
            ("apiToken", "bitbucket-api-token"),
        ] {
            if bitbucket.get(field).and_then(Value::as_str) == Some(SECRET_REDACTED) {
                moves.push(SecretMove {
                    from: from.to_owned(),
                    to: new_name("bitbucket", field, None),
                });
            }
        }
        hosts.insert("bitbucket".to_owned(), bitbucket.clone().into());
    }
    if let Some(github) = &legacy.github
        && !hosts.contains_key("github")
    {
        let tokens = github.get("tokens").unwrap_or(&Value::Null);
        for (server_host, value) in read_secret_field_values(tokens) {
            if let Some(server_host) = server_host
                && value == SECRET_REDACTED
            {
                let host = base64_url_encode(server_host.trim().to_lowercase());
                moves.push(SecretMove {
                    from: format!("github-token-{host}"),
                    to: new_name("github", "tokens", Some(server_host)),
                });
            }
        }
        hosts.insert("github".to_owned(), github.clone().into());
    }
    (hosts, moves)
}

fn copy_secret(home: &dyn Home, SecretMove { from, to }: &SecretMove) -> bool {
    let copied = home.get(from).and_then(|secret| match secret {
        Some(secret) => home.set(to, &secret),
        None => Ok(()),
    });
    if let Err(error) = &copied {
        tracing::warn!(
            error = error.tag(),
            "failed to copy a source control secret to its new name"
        );
    }
    copied.is_ok()
}

/// `moveInlineSettingsSecrets`: the settings without the secrets that are in the store now, if any.
fn move_inline_secrets(home: &dyn Home, settings: &Value) -> Option<Value> {
    let mut pending: Vec<SettingsSecret> = Vec::new();
    let keep = |secret: &SettingsSecret| SecretValue {
        value: secret.value.clone(),
        redacted: secret.redacted,
    };
    map_settings_secrets(settings, |secret| {
        if secret.kind == SettingsSecretKind::Field && !secret.redacted && !secret.value.is_empty()
        {
            pending.push(secret.clone());
        }
        keep(secret)
    });
    let mut moved = HashSet::new();
    for secret in pending {
        match home.set(&secret.secret_name, secret.value.as_bytes()) {
            Ok(()) => {
                moved.insert(secret.secret_name);
            }
            Err(error) => tracing::warn!(
                error = error.tag(),
                "failed to move a settings secret into the secret store"
            ),
        }
    }
    (!moved.is_empty()).then(|| {
        map_settings_secrets(settings, |secret| {
            if moved.contains(&secret.secret_name) {
                SecretValue {
                    value: String::new(),
                    redacted: true,
                }
            } else {
                keep(secret)
            }
        })
    })
}
