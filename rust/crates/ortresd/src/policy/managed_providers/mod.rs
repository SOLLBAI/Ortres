#![allow(dead_code)]

//! Port of `apps/server/src/policy/managedProviders.ts` lines 1–307: the drivers a policy may
//! name, the environment they launch from, and the overlay for one instance.
//!
//! `ServerSettings`, `ManagedPolicySummary` and provider instances are JSON values here.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use indexmap::IndexMap;
use ortres_provider::provider_acp_registry::client::acp_registry_client;
use ortres_provider::provider_cursor::client::cursor_client;
use ortres_provider::provider_fx::client::fx_client;
use ortres_provider::provider_grok::client::grok_client;
use ortres_provider::provider_kiro::client::kiro_client;
use ortres_provider::provider_muse::client::muse_client;
use ortres_provider::provider_noname::client::no_name_client;
use ortres_provider::provider_omp::client::omp_client;
use ortres_provider::provider_opencode::client::open_code_client;
use ortres_provider::provider_pi::client::pi_client;
use serde_json::{Map, Value, json};

pub mod make_managed_providers;

#[cfg(test)]
#[path = "overlay_tests.rs"]
mod overlay_tests;

/// `KnownDriver`.
pub(super) struct KnownDriver {
    pub(super) label: String,
    pub(super) config_fields: HashSet<String>,
    pub(super) has_default_instance: bool,
}

/// `Object.keys(CodexSettings.fields)`.
const CODEX_SETTINGS_FIELDS: [&str; 7] = [
    "setupMode",
    "enabled",
    "binaryPath",
    "homePath",
    "shadowHomePath",
    "launchArgs",
    "customModels",
];

/// `Object.keys(ClaudeSettings.fields)`.
const CLAUDE_SETTINGS_FIELDS: [&str; 7] = [
    "enabled",
    "binaryPath",
    "homePath",
    "customModels",
    "launchArgs",
    "autoCompactWindow",
    "idleCompaction",
];

/// `Object.keys(AntigravitySettings.fields)`.
const ANTIGRAVITY_SETTINGS_FIELDS: [&str; 7] = [
    "enabled",
    "authMethod",
    "apiKey",
    "gcpProject",
    "gcpLocation",
    "binaryPath",
    "customModels",
];

/// `PIN_BYPASS_FIELDS`.
///
/// Fields that make an instance launch without the settings a pin sets: managed Codex runs T3's
/// own runtime against OpenAI, and a server URL points OpenCode at a server it does not start. A
/// policy that owns a pin owns these too, holding each at the value given here, which clients
/// still send when they add an instance.
pub(super) fn pin_bypass_fields(driver: &str) -> &'static [(&'static str, &'static str)] {
    match driver {
        "codex" => &[("setupMode", "existing")],
        "opencode" => &[("serverUrl", "")],
        _ => &[],
    }
}

/// `KNOWN_DRIVERS`: drivers this build knows, by the names users see; a policy naming any other
/// is refused.
pub(super) static KNOWN_DRIVERS: LazyLock<IndexMap<String, KnownDriver>> = LazyLock::new(|| {
    let built_in = [
        ("codex", "Codex", CODEX_SETTINGS_FIELDS),
        ("claudeAgent", "Claude", CLAUDE_SETTINGS_FIELDS),
        ("antigravity", "Antigravity", ANTIGRAVITY_SETTINGS_FIELDS),
    ]
    .map(|(driver, label, fields)| {
        let known = KnownDriver {
            label: label.to_owned(),
            config_fields: fields.map(str::to_owned).into(),
            has_default_instance: true,
        };
        (driver.to_owned(), known)
    });
    let packaged = [
        cursor_client(),
        grok_client(),
        fx_client(),
        kiro_client(),
        muse_client(),
        no_name_client(),
        omp_client(),
        open_code_client(),
        pi_client(),
        acp_registry_client(),
    ]
    .map(|client| {
        let known = KnownDriver {
            label: client.label,
            config_fields: client.settings_schema.fields.into_keys().collect(),
            has_default_instance: client.has_default_instance.unwrap_or(true),
        };
        (client.driver_kind, known)
    });
    built_in.into_iter().chain(packaged).collect()
});

/// One entry of `knownDriverLabels`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownDriverLabel {
    pub driver: String,
    pub label: String,
}

/// `knownDriverLabels`: each driver a policy may name, with the label users see.
pub fn known_driver_labels() -> Vec<KnownDriverLabel> {
    KNOWN_DRIVERS
        .iter()
        .map(|(driver, known)| KnownDriverLabel {
            driver: driver.clone(),
            label: known.label.clone(),
        })
        .collect()
}

/// `PINNED_CONFIG_FIELDS`.
const PINNED_CONFIG_FIELDS: [&str; 2] = ["binaryPath", "launchArgs"];

/// `LAUNCH_CONFIG_FIELDS`.
///
/// Fields that decide what a provider starts and reads on startup; a driver has those its schema
/// has. Under a ceiling they are the administrator's: a wrapper binary, a skip-permissions flag,
/// or a config directory with allow rules each outrank Ortres's mode, and no flag filter stops a
/// wrapper.
pub(super) const LAUNCH_CONFIG_FIELDS: [&str; 7] = [
    "binaryPath",
    "launchArgs",
    "homePath",
    "shadowHomePath",
    "commandPath",
    "commandArgs",
    "serverUrl",
];

/// `ProviderWriteVerdict`.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderWriteVerdict {
    Allowed { settings: Value },
    Locked { path: String },
    Disallowed { instance_id: String, label: String },
}

/// `ManagedProviders`: how a policy's `limits.providers` shapes provider instances. Like settings
/// locks, pinned fields are laid over instances on every read and never written to the user's
/// settings file. The default is `unmanagedProviders`.
#[derive(Debug, Clone, Default)]
pub struct ManagedProviders {
    /// `None` allows every driver.
    pub(super) allowed: Option<HashSet<String>>,
    /// The drivers `limits.providers.instances` names, in its order.
    pub(super) pinned_drivers: Vec<String>,
    pub(super) rules: IndexMap<String, DriverRule>,
    pub(super) variable_key: VariableKey,
    /// Per driver, the instance fields users cannot change, for clients. `environment` alone
    /// means every variable.
    pub locked_instance_fields: Map<String, Value>,
}

/// `unmanagedProviders`.
pub fn unmanaged_providers() -> ManagedProviders {
    ManagedProviders::default()
}

/// `labelFor`.
pub(super) fn label_for(driver: &str) -> &str {
    KNOWN_DRIVERS
        .get(driver)
        .map_or(driver, |known| known.label.as_str())
}

/// `disallowedProviderMessage` (`packages/contracts/src/settings.ts`): why a provider the
/// administrator's policy leaves out cannot be used.
pub fn disallowed_provider_message(organization: Option<&str>, label: &str) -> String {
    let owner = organization.map_or_else(
        || "Your organization".to_owned(),
        |organization| format!("{organization}'s"),
    );
    format!("{owner} policy does not allow the {label} provider.")
}

/// `disallowedDriverReason`: why the policy clients were told about keeps `driver` from running,
/// or `None` when it may run.
pub fn disallowed_driver_reason(summary: Option<&Value>, driver: &str) -> Option<String> {
    let summary = summary?;
    let allowed = summary
        .pointer("/limits/providers/allowedDrivers")?
        .as_array()?;
    if allowed.iter().any(|allowed| allowed == driver) {
        return None;
    }
    let organization = summary.get("organization").and_then(Value::as_str);
    Some(disallowed_provider_message(organization, label_for(driver)))
}

/// `LAUNCH_OVERRIDE_VARIABLES`.
///
/// Variables that replace a provider's launch configuration. From the environment that starts the
/// server they are ignored under any policy, which can lock launch arguments in more than one way;
/// from an instance's own variables they are ignored when the policy locks launch arguments.
pub(super) const LAUNCH_OVERRIDE_VARIABLES: [&str; 1] = ["ORTRES_CODEX_LAUNCH_ARGS"];

type Environment = HashMap<String, String>;

enum HostPath {
    /// The host's own environment has no `PATH` when the drivers start.
    Absent,
    /// Reads through to the host, so that a refresh after launch reaches the drivers.
    Live,
    Set(String),
}

struct ManagedEnvironment {
    /// The host's variables when the policy was applied, without overrides and `PATH`.
    variables: Environment,
    path: Mutex<HostPath>,
}

/// What `providerHostEnvironment` returns.
pub struct ProviderHostEnvironment {
    host: Arc<Mutex<Environment>>,
    managed: Option<ManagedEnvironment>,
}

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ProviderHostEnvironment {
    /// The variables now: what a provider that starts now is given.
    pub fn variables(&self) -> Environment {
        let host = lock(&self.host);
        let Some(managed) = &self.managed else {
            return host.clone();
        };
        let path = match &*lock(&managed.path) {
            HostPath::Absent => None,
            HostPath::Live => ["PATH", "Path", "path"]
                .iter()
                .find_map(|name| host.get(*name).cloned()),
            HostPath::Set(value) => Some(value.clone()),
        };
        let mut variables = managed.variables.clone();
        variables.extend(path.map(|path| ("PATH".to_owned(), path)));
        variables
    }

    /// Writes `PATH`. Under a policy the host keeps its own.
    pub fn set_path(&self, value: String) {
        match &self.managed {
            Some(managed) => *lock(&managed.path) = HostPath::Set(value),
            None => {
                lock(&self.host).insert("PATH".to_owned(), value);
            }
        }
    }
}

/// `providerHostEnvironment`: the environment provider drivers launch from under the policy
/// clients were told about.
pub fn provider_host_environment(
    summary: Option<&Value>,
    environment: &Arc<Mutex<Environment>>,
) -> ProviderHostEnvironment {
    let managed = summary.map(|_| {
        let mut variables = lock(environment).clone();
        variables.retain(|name, _| !LAUNCH_OVERRIDE_VARIABLES.contains(&&*name.to_uppercase()));
        let before = variables.len();
        variables.retain(|name, _| name.to_uppercase() != "PATH");
        let path = if variables.len() == before {
            HostPath::Absent
        } else {
            HostPath::Live
        };
        ManagedEnvironment {
            variables,
            path: Mutex::new(path),
        }
    });
    ProviderHostEnvironment {
        host: Arc::clone(environment),
        managed,
    }
}

/// `HOME_VARIABLES`: each driver's home variable, and the settings that rewrite it at launch.
pub(super) fn home_variable(driver: &str) -> Option<(&'static str, &'static [&'static str])> {
    match driver {
        "claudeAgent" => Some(("CLAUDE_CONFIG_DIR", &["homePath"])),
        "codex" => Some(("CODEX_HOME", &["homePath", "shadowHomePath"])),
        _ => None,
    }
}

/// `configRecord`.
pub(super) fn config_record(instance: Option<&Value>) -> Map<String, Value> {
    instance
        .and_then(|instance| instance.get("config")?.as_object())
        .cloned()
        .unwrap_or_default()
}

/// `configValue`: empty strings and empty lists are how clients clear a field, so they count as
/// unset.
pub(super) fn config_value<'a>(instance: Option<&'a Value>, field: &str) -> Option<&'a Value> {
    let value = instance?.get("config")?.as_object()?.get(field)?;
    let empty =
        value.as_str().is_some_and(str::is_empty) || value.as_array().is_some_and(Vec::is_empty);
    (!empty).then_some(value)
}

/// `sameValue`: equal as `JSON.stringify` writes them, so the order of keys counts.
pub(super) fn same_value(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => {
            let [left_text, right_text] = [left, right].map(Value::to_string);
            left_text == right_text
                || left
                    .as_f64()
                    .is_some_and(|left| right.as_f64() == Some(left))
        }
        (None, None) => true,
        _ => false,
    }
}

/// `sameVariable`.
pub(super) fn same_variable(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => ["value", "sensitive"]
            .iter()
            .all(|key| same_value(left.get(key), right.get(key))),
        (None, None) => true,
        _ => false,
    }
}

/// `pinnedFields`.
pub(super) fn pinned_fields(pin: &Value) -> Vec<&'static str> {
    PINNED_CONFIG_FIELDS
        .into_iter()
        .filter(|field| pin.get(field).is_some())
        .collect()
}

/// The `environment` rule of a [`DriverRule`]: `All` runs with only pinned variables, `Locked`
/// lets them win, `Fill` fills gaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EnvironmentRule {
    All,
    Locked,
    Fill,
}

/// `DriverRule`: what the administrator owns on one driver's instances. `config` fields take the
/// pin or the default, never the user's value; `fill` fields take the pin only where the user left
/// them empty.
#[derive(Debug, Clone)]
pub(super) struct DriverRule {
    /// `ManagedProviderInstance`.
    pub(super) pin: Option<Value>,
    pub(super) config: Vec<&'static str>,
    pub(super) fill: Vec<&'static str>,
    pub(super) environment: EnvironmentRule,
}

impl DriverRule {
    /// `pinnedValue`.
    pub(super) fn pinned_value(&self, field: &str) -> Option<&Value> {
        self.pin.as_ref()?.get(field)
    }

    /// `rule.pin?.environment ?? []`.
    pub(super) fn pinned_variables(&self) -> &[Value] {
        self.pinned_value("environment")
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice)
    }
}

/// `variableKey`. Windows reads a variable name without regard to case, so there a lock covers
/// every spelling.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct VariableKey {
    pub(super) ignores_case: bool,
}

impl VariableKey {
    pub(super) fn of(self, name: &str) -> String {
        if self.ignores_case {
            name.to_uppercase()
        } else {
            name.to_owned()
        }
    }

    pub(super) fn named(self, variable: &Value) -> String {
        self.of(name_of(variable))
    }

    pub(super) fn overrides(self) -> HashSet<String> {
        LAUNCH_OVERRIDE_VARIABLES.map(|name| self.of(name)).into()
    }
}

pub(super) fn name_of(variable: &Value) -> &str {
    variable["name"].as_str().unwrap_or_default()
}

/// `instance.environment ?? []`.
pub(super) fn environment_of(instance: Option<&Value>) -> &[Value] {
    instance
        .and_then(|instance| instance.get("environment")?.as_array())
        .map_or(&[], Vec::as_slice)
}

/// `instance` without its `config` and `environment`.
pub(super) fn envelope_of(instance: &Value) -> Map<String, Value> {
    let mut envelope = instance.as_object().cloned().unwrap_or_default();
    envelope.shift_remove("config");
    envelope.shift_remove("environment");
    envelope
}

/// `overlayInstance`.
pub(super) fn overlay_instance(
    instance: &Value,
    rule: &DriverRule,
    variable_key: VariableKey,
) -> Value {
    let mut config = config_record(Some(instance));
    for field in &rule.config {
        match rule.pinned_value(field) {
            None => {
                config.shift_remove(*field);
            }
            Some(value) => {
                config.insert((*field).to_owned(), value.clone());
            }
        }
    }
    for field in &rule.fill {
        if config_value(Some(instance), field).is_none()
            && let Some(value) = rule.pinned_value(field)
        {
            config.insert((*field).to_owned(), value.clone());
        }
    }
    let pinned_environment: Vec<Value> = rule
        .pinned_variables()
        .iter()
        .map(|variable| {
            json!({ "name": variable["name"], "value": variable["value"], "sensitive": false })
        })
        .collect();
    let mut environment = Vec::new();
    if rule.environment == EnvironmentRule::All {
        environment = pinned_environment;
    } else {
        let pinned_by_name: HashMap<String, &Value> = pinned_environment
            .iter()
            .map(|variable| (variable_key.named(variable), variable))
            .collect();
        let mut seen = HashSet::new();
        // A user's override would replace launch arguments the administrator locked.
        let overrides = if rule.config.contains(&"launchArgs") {
            variable_key.overrides()
        } else {
            HashSet::new()
        };
        // The last entry for a name wins at launch, so a lock replaces every entry with that name.
        for variable in environment_of(Some(instance)) {
            let key = variable_key.named(variable);
            if overrides.contains(&key) {
                continue;
            }
            let pinned = pinned_by_name
                .get(&key)
                .filter(|_| rule.environment == EnvironmentRule::Locked);
            match pinned {
                None => environment.push(variable.clone()),
                Some(pinned) if !seen.contains(&key) => environment.push((*pinned).clone()),
                Some(_) => {}
            }
            seen.insert(key);
        }
        for pinned in &pinned_environment {
            if !seen.contains(&variable_key.named(pinned)) {
                environment.push(pinned.clone());
            }
        }
    }
    let mut overlaid = envelope_of(instance);
    if instance.get("config").is_some() || !config.is_empty() {
        overlaid.insert("config".to_owned(), Value::Object(config));
    }
    if !environment.is_empty() {
        overlaid.insert("environment".to_owned(), Value::Array(environment));
    }
    Value::Object(overlaid)
}
