//! What the providers page reads out of the server's configuration and what it sends back:
//! `ProviderSettingsPanel.tsx`, `ProviderInstanceCard.tsx`, `providerStatus.ts` and the logic
//! files beside them.

use ortres_shared::background_activity_settings::{
    BackgroundActivityOverrides, BackgroundActivityProfile, BackgroundActivityProfileSelection,
    BackgroundActivitySettings, DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL,
    DEFAULT_BACKGROUND_ACTIVITY_PROFILE, DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL,
    ResolvedBackgroundActivitySettings, ServerSettings, get_background_activity_base_profile,
    get_background_activity_preset_settings, resolve_server_background_activity_settings,
};
use serde_json::{Map, Value, json};

use super::drivers::{ConfigField, DRIVERS, Driver, driver};
use super::strings as copy;
use crate::screens::settings::connected::{flag, list, text};

/// `DEFAULT_DISABLED_PROVIDER_DRIVERS`: every built-in harness waits to be turned on.
fn off_by_default(kind: &str) -> bool {
    driver(kind).is_some_and(|driver| driver.has_default)
}

/// `resolveProviderInstanceEnabled`
pub fn enabled(instance: &Value) -> bool {
    let envelope = flag(instance, "enabled");
    let config = instance
        .get("config")
        .and_then(|config| flag(config, "enabled"));
    if envelope == Some(false) || config == Some(false) {
        return false;
    }
    envelope
        .or(config)
        .unwrap_or_else(|| !text(instance, "driver").is_some_and(off_by_default))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub driver: String,
    /// The stored instance, or the bare one a default slot starts from.
    pub instance: Value,
    pub is_default: bool,
    /// Something is stored for this slot, so it can be reset.
    pub stored: bool,
}

impl Row {
    pub fn definition(&self) -> Option<&'static Driver> {
        driver(&self.driver)
    }

    pub fn name(&self) -> String {
        text(&self.instance, "displayName")
            .or_else(|| self.definition().map(|driver| driver.label))
            .unwrap_or(&self.driver)
            .to_owned()
    }

    pub fn enabled(&self) -> bool {
        enabled(&self.instance)
    }

    pub fn config(&self) -> &Value {
        self.instance.get("config").unwrap_or(&Value::Null)
    }
}

fn instances(config: &Value) -> impl Iterator<Item = (&String, &Value)> {
    config
        .get("settings")
        .and_then(|settings| settings.get("providerInstances"))
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
}

pub fn live_provider<'a>(config: &'a Value, id: &str) -> Option<&'a Value> {
    list(config, "providers")
        .iter()
        .find(|provider| text(provider, "instanceId") == Some(id))
}

/// The instances in the web app's order: per harness its own slot and then the added ones, and
/// last those of harnesses this app does not know.
pub fn rows(config: &Value) -> Vec<Row> {
    let mut rows = Vec::new();
    for driver in DRIVERS {
        if driver.kind == "cursor" && live_provider(config, "cursor").is_none() {
            continue;
        }
        let own = instances(config).find(|(id, _)| *id == driver.kind);
        let instance = own.map_or_else(|| json!({ "driver": driver.kind }), |(_, it)| it.clone());
        if own.is_some() || (driver.has_default && enabled(&instance)) {
            rows.push(Row {
                id: driver.kind.to_owned(),
                driver: driver.kind.to_owned(),
                instance,
                is_default: true,
                stored: own.is_some(),
            });
        }
        for (id, instance) in instances(config) {
            if id != driver.kind && text(instance, "driver") == Some(driver.kind) {
                rows.push(added_row(id, instance));
            }
        }
    }
    for (id, instance) in instances(config) {
        if !rows.iter().any(|row| row.id == *id) {
            rows.push(added_row(id, instance));
        }
    }
    rows
}

fn added_row(id: &str, instance: &Value) -> Row {
    Row {
        id: id.to_owned(),
        driver: text(instance, "driver").unwrap_or_default().to_owned(),
        instance: instance.clone(),
        is_default: false,
        stored: true,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusKey {
    Disabled,
    Error,
    Neutral,
    Ready,
    Warning,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub key: StatusKey,
    pub headline: String,
    pub detail: Option<String>,
}

/// `providerAuthLabel`
fn auth_label(auth: &Value) -> Option<&str> {
    match text(auth, "type") {
        Some("customEndpoint") => Some(copy::CUSTOM_API_ENDPOINT),
        kind => text(auth, "label").or(kind),
    }
}

/// `getProviderStatusKey` and `getProviderSummary`
pub fn status(provider: Option<&Value>, enabled: bool) -> Status {
    let make = |key, headline: String, detail: Option<&str>| Status {
        key,
        headline,
        detail: detail.map(str::to_owned),
    };
    if !enabled {
        return make(StatusKey::Disabled, copy::DISABLED.to_owned(), None);
    }
    let checking = || {
        make(
            StatusKey::Warning,
            copy::CHECKING_STATUS.to_owned(),
            Some(copy::WAITING_FOR_REPORT),
        )
    };
    let Some(provider) = provider else {
        return checking();
    };
    let message = text(provider, "message");
    let state = text(provider, "status").unwrap_or("warning");
    let installed = flag(provider, "installed").unwrap_or(false);
    let auth = provider.get("auth").unwrap_or(&Value::Null);
    let auth_status = text(auth, "status").unwrap_or("unknown");
    // Antigravity's health check verifies the installation, not the Google sign-in.
    let unchecked = text(provider, "driver") == Some("antigravity")
        && installed
        && state == "warning"
        && auth_status == "unknown"
        && matches!(
            text(auth, "type"),
            None | Some("oauth-personal" | "oauth-business")
        );
    let key = match state {
        _ if unchecked => StatusKey::Neutral,
        "ready" => StatusKey::Ready,
        "error" => StatusKey::Error,
        "disabled" => StatusKey::Disabled,
        _ => StatusKey::Warning,
    };
    let with_method = |base: &str| {
        auth_label(auth).map_or_else(|| base.to_owned(), |method| format!("{base} · {method}"))
    };
    if state == "disabled" {
        return make(
            key,
            copy::DISABLED.to_owned(),
            message.or(Some(copy::DISABLED_DETAIL)),
        );
    }
    if !installed && flag(provider, "checking") == Some(true) {
        return Status { key, ..checking() };
    }
    if !installed {
        return make(
            key,
            copy::NOT_FOUND.to_owned(),
            message.or(Some(copy::NOT_FOUND_DETAIL)),
        );
    }
    if auth_status == "unauthenticated" {
        return make(key, with_method(copy::NOT_AUTHENTICATED), message);
    }
    if unchecked {
        return make(key, copy::SIGN_IN_NOT_CHECKED.to_owned(), message);
    }
    match state {
        "warning" => make(
            key,
            copy::NEEDS_ATTENTION.to_owned(),
            message.or(Some(copy::NEEDS_ATTENTION_DETAIL)),
        ),
        "error" => make(
            key,
            copy::UNAVAILABLE.to_owned(),
            message.or(Some(copy::UNAVAILABLE_DETAIL)),
        ),
        _ if auth_status == "authenticated" => make(key, with_method(copy::AUTHENTICATED), message),
        _ => make(key, copy::AVAILABLE.to_owned(), message),
    }
}

/// `getProviderVersionLabel`
pub fn version_label(version: &str) -> String {
    antigravity_version(version).unwrap_or_else(|| {
        if version.starts_with(|first: char| first.is_ascii_digit()) {
            format!("v{version}")
        } else {
            version.to_owned()
        }
    })
}

/// `agy_acp_server_YYYYMMDD_N` with an optional candidate name.
fn antigravity_version(version: &str) -> Option<String> {
    let mut parts = version.strip_prefix("agy_acp_server_")?.splitn(3, '_');
    let date = parts.next()?;
    let number = parts.next()?;
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if date.len() != 8 || !digits(date) || !digits(number) {
        return None;
    }
    let candidate = parts.next().map(|name| format!(" {name}"));
    Some(format!(
        "{}-{}-{}{}",
        &date[..4],
        &date[4..6],
        &date[6..],
        candidate.unwrap_or_default()
    ))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Advice {
    pub title: &'static str,
    pub detail: String,
    pub command: Option<String>,
    pub strong: bool,
    /// The version `server.updateProvider` is asked for; `None` for the latest one.
    pub target: Option<String>,
    /// Whether the server can run the update itself.
    pub can_run: bool,
}

/// `getProviderVersionAdvisoryPresentation`, `isProviderSettingsUpdateCandidate` and
/// `canInstallRecommended`
pub fn advice(provider: &Value, enabled: bool) -> Option<Advice> {
    let none = Value::Null;
    let version = provider.get("versionAdvisory").unwrap_or(&none);
    let compatibility = provider.get("compatibilityAdvisory").unwrap_or(&none);
    let latest_is_incompatible = matches!(
        text(compatibility, "latestVersionStatus"),
        Some("broken" | "unsupported")
    );
    let command = text(version, "updateCommand").map(str::to_owned);
    let can_update = enabled
        && !latest_is_incompatible
        && text(version, "status") == Some("behind_latest")
        && flag(version, "canUpdate") == Some(true)
        && command.is_some();
    let title = match text(compatibility, "status") {
        Some("graceful") => Some(copy::LIMITED_SUPPORT),
        Some("unsupported") => Some(copy::UNSUPPORTED_VERSION),
        Some("broken") => Some(copy::KNOWN_BROKEN_VERSION),
        _ => None,
    };
    if let Some(title) = title.filter(|_| enabled) {
        let target = text(compatibility, "recommendedVersion").map(str::to_owned);
        let message = text(compatibility, "message");
        let recommendation = target
            .as_deref()
            .map(version_label)
            .or_else(|| text(compatibility, "recommendedRange").map(str::to_owned));
        let detail = message.map(str::to_owned).unwrap_or_else(|| {
            recommendation.map_or_else(
                || copy::UPDATE_FOR_SUPPORT.to_owned(),
                |version| format!("Use {version} for full support."),
            )
        });
        let hides_command = target.is_some()
            || latest_is_incompatible
            || text(version, "status") == Some("current");
        return Some(Advice {
            title,
            detail,
            command: command.filter(|_| !hides_command),
            strong: title != copy::LIMITED_SUPPORT,
            can_run: if target.is_some() {
                message.is_some() && flag(version, "canInstallVersion") == Some(true)
            } else {
                can_update
            },
            target,
        });
    }
    if matches!(text(version, "status"), None | Some("current" | "unknown"))
        || latest_is_incompatible
    {
        return None;
    }
    let detail = text(version, "message").map_or_else(
        || {
            text(version, "latestVersion").map_or_else(
                || copy::UPDATE_LATEST.to_owned(),
                |latest| format!("Update available: install {}.", version_label(latest)),
            )
        },
        str::to_owned,
    );
    Some(Advice {
        title: copy::UPDATE_AVAILABLE,
        detail,
        command,
        strong: false,
        target: None,
        can_run: can_update,
    })
}

/// What an update that runs or has ended says.
#[derive(Clone, Debug, PartialEq)]
pub enum UpdateState {
    Running(Option<String>),
    Problem(String),
    /// Installed, and the running provider still has the old version.
    Restart(String),
}

pub fn update_state(provider: &Value) -> Option<UpdateState> {
    let state = provider.get("updateState")?;
    let message = text(state, "message").map(str::to_owned);
    match text(state, "status")? {
        "queued" | "running" => Some(UpdateState::Running(message)),
        "failed" | "unchanged" => message.map(UpdateState::Problem),
        "succeeded" => {
            let installed = text(provider, "installedVersion")?;
            let running = text(provider, "version")?;
            message
                .filter(|_| installed != running)
                .map(UpdateState::Restart)
        }
        _ => None,
    }
}

/// `instance` with `key` set, or without it for `None`.
pub fn with_field(instance: &Value, key: &str, value: Option<Value>) -> Value {
    let mut fields = instance.as_object().cloned().unwrap_or_default();
    match value {
        Some(value) => fields.insert(key.to_owned(), value),
        None => fields.shift_remove(key),
    };
    Value::Object(fields)
}

/// `nextProviderConfigWithFieldValue`; `None` when the harness does not accept the value.
pub fn with_config(config: &Value, field: &ConfigField, value: &str) -> Option<Option<Value>> {
    if field.key == "autoCompactWindow" && !accepts_compact_window(value.trim()) {
        return None;
    }
    let mut fields = config.as_object().cloned().unwrap_or_default();
    if value.trim().is_empty() && !field.persist_empty {
        fields.shift_remove(field.key);
    } else {
        fields.insert(field.key.to_owned(), json!(value.trim()));
    }
    Some((!fields.is_empty()).then_some(Value::Object(fields)))
}

/// Empty, or 100,000 to 1,000,000 tokens.
pub fn accepts_compact_window(value: &str) -> bool {
    value.is_empty()
        || value == "1000000"
        || (value.len() == 6
            && !value.starts_with('0')
            && value.bytes().all(|byte| byte.is_ascii_digit()))
}

/// `buildProviderInstanceUpdatePatch`: the request that stores `next`. Turning off the instance
/// that writes titles and commit messages gives that work back to the default one.
pub fn upsert(config: &Value, row: &Row, next: Value) -> Value {
    let settings = config.get("settings").unwrap_or(&Value::Null);
    let writes_text = settings
        .get("textGenerationModelSelection")
        .and_then(|selection| text(selection, "instanceId"))
        == Some(&row.id);
    let mut patch = Map::new();
    if row.enabled() && !enabled(&next) && writes_text {
        patch.insert(
            "textGenerationModelSelection".to_owned(),
            json!({
                "instanceId": "codex",
                "model": "gpt-6-luna",
                "options": [{ "id": "reasoningEffort", "value": "low" }],
            }),
        );
        if let Some(explicit) = settings.get("textGenerationModelSelectionExplicit") {
            patch.insert(
                "textGenerationModelSelectionExplicit".to_owned(),
                explicit.clone(),
            );
        }
    }
    json!({
        "patch": patch,
        "providerInstanceMutation": {
            "operation": "upsert",
            "instanceId": row.id,
            "instance": next,
        },
    })
}

pub fn remove(id: &str) -> Value {
    json!({
        "patch": {},
        "providerInstanceMutation": { "operation": "remove", "instanceId": id },
    })
}

pub fn create(id: &str, instance: Value) -> Value {
    json!({
        "patch": {},
        "providerInstanceMutation": {
            "operation": "create",
            "instanceId": id,
            "instance": instance,
        },
    })
}

/// The registry agent whose downloaded files go when its instance is deleted.
pub fn managed_agent(row: &Row) -> Option<String> {
    (row.driver == super::drivers::ACP_REGISTRY && text(row.config(), "source") != Some("local"))
        .then(|| text(row.config(), "agentId").map(str::to_owned))
        .flatten()
}

/// `normalizeProviderAccentColor`
pub fn accent_color(value: &str) -> Option<&str> {
    let value = value.trim();
    let digits = value.strip_prefix('#')?;
    (digits.len() == 6 && digits.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(value)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Variable {
    pub name: String,
    /// Empty when the server keeps the value to itself.
    pub value: String,
    pub sensitive: bool,
    pub saved_secret: bool,
}

/// The variables of an instance that have no field of their own.
pub fn variables(row: &Row) -> Vec<Variable> {
    let own = row
        .definition()
        .map_or(&[][..], |driver| driver.environment);
    list(&row.instance, "environment")
        .iter()
        .filter_map(|variable| {
            let name = text(variable, "name")?;
            if own.iter().any(|field| field.name == name) {
                return None;
            }
            let hidden = flag(variable, "valueRedacted") == Some(true);
            let value = variable.get("value").and_then(Value::as_str);
            Some(Variable {
                name: name.to_owned(),
                value: value.filter(|_| !hidden).unwrap_or_default().to_owned(),
                sensitive: flag(variable, "sensitive").unwrap_or(true),
                saved_secret: hidden,
            })
        })
        .collect()
}

pub fn has_variable(row: &Row, name: &str) -> bool {
    list(&row.instance, "environment")
        .iter()
        .any(|variable| text(variable, "name") == Some(name))
}

/// `ENVIRONMENT_VARIABLE_NAME_PATTERN`
pub fn is_variable_name(name: &str) -> bool {
    name.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_')
        && name
            .chars()
            .all(|letter| letter.is_ascii_alphanumeric() || letter == '_')
}

/// The instance with `name` set to `value`, or without it for `None`. Other variables go back as
/// they came, so a saved secret stays saved.
pub fn with_variable(row: &Row, name: &str, value: Option<(&str, bool)>) -> Value {
    let mut environment = list(&row.instance, "environment").to_vec();
    let place = environment
        .iter()
        .position(|variable| text(variable, "name") == Some(name));
    let next = value
        .map(|(value, sensitive)| json!({ "name": name, "value": value, "sensitive": sensitive }));
    match (place, next) {
        (Some(place), Some(next)) => environment[place] = next,
        (Some(place), None) => {
            environment.remove(place);
        }
        (None, Some(next)) => environment.push(next),
        (None, None) => {}
    }
    let environment = (!environment.is_empty()).then_some(Value::Array(environment));
    with_field(&row.instance, "environment", environment)
}

/// `validateInstanceId`
pub fn instance_id_error(id: &str, taken: impl Fn(&str) -> bool) -> Option<String> {
    let starts_right = id.starts_with(|first: char| first.is_ascii_alphabetic());
    let known_letters = id
        .chars()
        .all(|letter| letter.is_ascii_alphanumeric() || matches!(letter, '-' | '_'));
    if id.is_empty() {
        Some(copy::ID_REQUIRED.to_owned())
    } else if id.len() > 64 {
        Some(copy::ID_TOO_LONG.to_owned())
    } else if !starts_right || !known_letters {
        Some(copy::ID_LETTERS.to_owned())
    } else if taken(id) {
        Some(format!("An instance named '{id}' already exists."))
    } else {
        None
    }
}

/// Ids an added instance cannot take.
pub fn taken_ids(config: &Value) -> std::collections::HashSet<String> {
    ["codex", "claudeAgent"]
        .into_iter()
        .map(str::to_owned)
        .chain(instances(config).map(|(id, _)| id.clone()))
        .collect()
}

/// The registered inference servers as `(id, label, enabled)`.
pub fn inference_servers(config: &Value) -> Vec<(String, String, bool)> {
    config
        .get("settings")
        .and_then(|settings| settings.get("inferenceServers"))
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(id, server)| {
            let name = text(server, "displayName").unwrap_or(id);
            (
                id.clone(),
                name.to_owned(),
                flag(server, "enabled").unwrap_or(true),
            )
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct UsageSource {
    pub id: String,
    pub label: String,
    pub description: String,
}

/// `settings.usageLimitSources`. The stored key never leaves the server.
pub fn usage_sources(config: &Value) -> Vec<UsageSource> {
    let sources = config
        .get("settings")
        .and_then(|settings| settings.get("usageLimitSources"))
        .and_then(Value::as_object);
    sources
        .into_iter()
        .flatten()
        .map(|(id, source)| {
            let url = text(source, "url").unwrap_or_default();
            let label = text(source, "label").unwrap_or(url);
            let kind = if text(source, "kind") == Some("http") {
                copy::HTTP_QUOTA_SOURCE
            } else {
                copy::CLI_PROXY
            };
            let mut description = kind.to_owned();
            if flag(source, "enabled") == Some(false) {
                description.push_str(" · Disabled");
            }
            if label != url {
                description.push_str(&format!(" · {url}"));
            }
            UsageSource {
                id: id.clone(),
                label: label.to_owned(),
                description,
            }
        })
        .collect()
}

/// The part of a web address after its scheme, without a user or password in it.
fn web_host(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next()?;
    (!host.is_empty() && !host.contains('@') && !host.contains(char::is_whitespace)).then_some(host)
}

/// Whether the add dialog can save: an HTTP source needs a web address, a hub also its key.
pub fn can_add_source(http: bool, url: &str, key: &str) -> bool {
    if http {
        web_host(url.trim()).is_some()
    } else {
        !url.trim().is_empty() && !key.trim().is_empty()
    }
}

/// `sourceIdFromUrl`: the saved source of the same address, or a name no other source has.
pub fn usage_source_id(config: &Value, http: bool, url: &str) -> String {
    let kind = if http { "http" } else { "cliproxy" };
    let sources = config
        .get("settings")
        .and_then(|settings| settings.get("usageLimitSources"))
        .and_then(Value::as_object);
    let saved = sources
        .into_iter()
        .flatten()
        .find(|(_, source)| text(source, "kind") == Some(kind) && text(source, "url") == Some(url));
    if let Some((id, _)) = saved {
        return id.clone();
    }
    let mut slug = String::new();
    for letter in web_host(url).unwrap_or(url).to_lowercase().chars() {
        if letter.is_ascii_alphanumeric() || matches!(letter, '.' | '-') {
            slug.push(letter);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-');
    let base = format!("{kind}-{}", if slug.is_empty() { "source" } else { slug });
    let taken = |id: &str| sources.is_some_and(|sources| sources.contains_key(id));
    let mut id = base.clone();
    let mut suffix = 2;
    while taken(&id) {
        id = format!("{base}-{suffix}");
        suffix += 1;
    }
    id
}

/// `globalIdleCompaction`
pub fn idle_compaction(settings: &Value) -> &str {
    text(settings, "idleCompaction")
        .or_else(|| text(settings, "compactIdleThreads"))
        .unwrap_or(if flag(settings, "compactIdleThreads") == Some(true) {
            "beforeCacheExpires"
        } else {
            "onReturn"
        })
}

/// A server from before modes has only the on/off switch, so it cannot store "Never".
pub fn stores_never(settings: &Value) -> bool {
    settings.get("idleCompaction").is_some() || text(settings, "compactIdleThreads").is_some()
}

/// `idleCompactionPatch`
pub fn idle_compaction_patch(settings: &Value, mode: &str) -> Value {
    if settings.get("idleCompaction").is_some() {
        json!({ "idleCompaction": mode })
    } else if stores_never(settings) {
        json!({ "compactIdleThreads": mode })
    } else {
        json!({ "compactIdleThreads": mode == "beforeCacheExpires" })
    }
}

fn profile(name: Option<&str>) -> Option<BackgroundActivityProfile> {
    match name? {
        "balanced" => Some(BackgroundActivityProfile::Balanced),
        "performance" => Some(BackgroundActivityProfile::Performance),
        "battery-saver" => Some(BackgroundActivityProfile::BatterySaver),
        _ => None,
    }
}

fn profile_name(profile: BackgroundActivityProfile) -> &'static str {
    match profile {
        BackgroundActivityProfile::Balanced => "balanced",
        BackgroundActivityProfile::Performance => "performance",
        BackgroundActivityProfile::BatterySaver => "battery-saver",
    }
}

fn background_activity(settings: &Value) -> BackgroundActivitySettings {
    let stored = settings.get("backgroundActivity").unwrap_or(&Value::Null);
    let overrides = stored.get("overrides").unwrap_or(&Value::Null);
    let millis = |key: &str| overrides.get(key).and_then(Value::as_f64);
    let selection = match text(stored, "profile") {
        Some("custom") => BackgroundActivityProfileSelection::Custom,
        Some("performance") => BackgroundActivityProfileSelection::Performance,
        Some("battery-saver") => BackgroundActivityProfileSelection::BatterySaver,
        _ => BackgroundActivityProfileSelection::Balanced,
    };
    BackgroundActivitySettings {
        schema_version: 1,
        profile: selection,
        base_profile: profile(text(stored, "baseProfile")),
        overrides: BackgroundActivityOverrides {
            automatic_git_fetch_interval: millis("automaticGitFetchInterval"),
            provider_health_refresh_interval: millis("providerHealthRefreshInterval"),
            host_power_monitor_active_interval: millis("hostPowerMonitorActiveInterval"),
            host_power_monitor_idle_interval: millis("hostPowerMonitorIdleInterval"),
            pause_when_host_locked: flag(overrides, "pauseWhenHostLocked"),
            pause_when_host_low_power: flag(overrides, "pauseWhenHostLowPower"),
            pause_when_client_low_power: flag(overrides, "pauseWhenClientLowPower"),
            pause_when_on_battery: flag(overrides, "pauseWhenOnBattery"),
        },
    }
}

fn resolved_activity(settings: &Value) -> ResolvedBackgroundActivitySettings {
    let millis = |key: &str, fallback| {
        settings
            .get(key)
            .and_then(Value::as_f64)
            .unwrap_or(fallback)
    };
    resolve_server_background_activity_settings(&ServerSettings {
        background_activity: background_activity(settings),
        background_activity_profile: profile(text(settings, "backgroundActivityProfile"))
            .unwrap_or(DEFAULT_BACKGROUND_ACTIVITY_PROFILE),
        automatic_git_fetch_interval: millis(
            "automaticGitFetchInterval",
            DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL,
        ),
        provider_health_refresh_interval: millis(
            "providerHealthRefreshInterval",
            DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL,
        ),
    })
}

/// The health check interval in seconds, and the one of the chosen profile.
pub fn health_interval(settings: &Value) -> (u64, u64) {
    let resolved = resolved_activity(settings);
    let preset = get_background_activity_preset_settings(resolved.profile);
    let seconds = |millis: f64| (millis / 1_000.0).round().max(0.0) as u64;
    (
        seconds(resolved.provider_health_refresh_interval),
        seconds(preset.provider_health_refresh_interval),
    )
}

/// `backgroundActivityOverrideSettings`; `None` goes back to the profile's interval.
pub fn health_interval_patch(settings: &Value, seconds: Option<u64>) -> Value {
    let resolved = resolved_activity(settings);
    let mut overrides = json!({
        "automaticGitFetchInterval": resolved.automatic_git_fetch_interval as u64,
        "hostPowerMonitorActiveInterval": resolved.host_power_monitor_active_interval as u64,
        "hostPowerMonitorIdleInterval": resolved.host_power_monitor_idle_interval as u64,
        "pauseWhenHostLocked": resolved.pause_when_host_locked,
        "pauseWhenHostLowPower": resolved.pause_when_host_low_power,
        "pauseWhenClientLowPower": resolved.pause_when_client_low_power,
        "pauseWhenOnBattery": resolved.pause_when_on_battery,
    });
    if let Some(seconds) = seconds {
        overrides["providerHealthRefreshInterval"] = json!(seconds * 1_000);
    }
    let base = get_background_activity_base_profile(&background_activity(settings));
    json!({
        "backgroundActivity": {
            "schemaVersion": 1,
            "profile": "custom",
            "baseProfile": profile_name(base),
            "overrides": overrides,
        },
    })
}

/// Whether an administrator's policy leaves this harness usable.
pub fn driver_allowed(config: &Value, kind: &str) -> bool {
    policy(config)
        .and_then(|policy| policy.get("allowedDrivers"))
        .and_then(Value::as_array)
        .is_none_or(|allowed| allowed.iter().any(|driver| driver.as_str() == Some(kind)))
}

fn policy(config: &Value) -> Option<&Value> {
    config.get("managedPolicy")?.get("limits")?.get("providers")
}

/// `managedInstanceLocks`: whether the policy pins `field`, such as `config.binaryPath` or
/// `environment`, on instances of this harness.
pub fn locked(config: &Value, kind: &str, field: &str) -> bool {
    policy(config)
        .and_then(|policy| policy.get("lockedInstanceFields"))
        .map(|locked| list(locked, kind))
        .is_some_and(|fields| fields.iter().any(|locked| locked.as_str() == Some(field)))
}

pub fn managed_by(config: &Value) -> String {
    let organization = config
        .get("managedPolicy")
        .and_then(|policy| text(policy, "organization"))
        .unwrap_or_default();
    format!("Managed by {organization}.")
}
