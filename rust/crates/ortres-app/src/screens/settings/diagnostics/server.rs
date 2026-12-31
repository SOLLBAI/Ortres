//! What the server answers, read into the model. Effect `Option`s arrive as `{_tag, value}`.

use ortres_shared::background_activity_settings as activity;
use serde_json::{Map, Value, json};

use super::{
    BackgroundActivity, HistorySnapshot, MonitorProcess, MonitorSnapshot, ProcessSnapshot,
    parse_history_snapshot, parse_monitor_process, parse_monitor_snapshot, parse_process_snapshot,
};

/// The value of an `Option`, or null.
pub fn some(value: &Value) -> Value {
    value["value"].clone()
}

pub fn process_snapshot(value: &Value) -> ProcessSnapshot {
    let mut value = value.clone();
    value["error"] = some(&value["error"])["message"].clone();
    parse_process_snapshot(&value)
}

pub fn history_snapshot(value: &Value) -> HistorySnapshot {
    let mut value = value.clone();
    value["error"] = some(&value["error"])["message"].clone();
    parse_history_snapshot(&value)
}

pub fn monitor_processes(value: &Value) -> Vec<MonitorProcess> {
    let processes = value["processes"].as_array().into_iter().flatten();
    processes.map(parse_monitor_process).collect()
}

pub fn monitor_snapshot(value: &Value) -> MonitorSnapshot {
    let mut value = value.clone();
    value["power"]["speedLimitPercent"] = some(&value["speedLimitPercent"]);
    for key in ["sidecarVersion", "sidecarPid"] {
        value["health"][key] = some(&value["health"][key]);
    }
    for source in ["native", "desktop"] {
        value["health"][source]["message"] = some(&value["health"][source]["lastError"]);
    }
    parse_monitor_snapshot(&value)
}

fn profile(name: &str) -> Option<activity::BackgroundActivityProfile> {
    match name {
        "balanced" => Some(activity::BackgroundActivityProfile::Balanced),
        "performance" => Some(activity::BackgroundActivityProfile::Performance),
        "battery-saver" => Some(activity::BackgroundActivityProfile::BatterySaver),
        _ => None,
    }
}

fn profile_name(profile: activity::BackgroundActivityProfile) -> &'static str {
    match profile {
        activity::BackgroundActivityProfile::Balanced => "balanced",
        activity::BackgroundActivityProfile::Performance => "performance",
        activity::BackgroundActivityProfile::BatterySaver => "battery-saver",
    }
}

fn resolved(settings: &Value) -> activity::ResolvedBackgroundActivitySettings {
    activity::resolve_server_background_activity_settings(&stored(settings))
}

fn stored(settings: &Value) -> activity::ServerSettings {
    use activity::BackgroundActivityProfileSelection as Selection;
    let stored = &settings["backgroundActivity"];
    let overrides = &stored["overrides"];
    let millis = |key: &str| overrides[key].as_f64();
    let flag = |key: &str| overrides[key].as_bool();
    let balanced = activity::BackgroundActivityProfile::Balanced;
    activity::ServerSettings {
        background_activity: activity::BackgroundActivitySettings {
            schema_version: 1,
            profile: match stored["profile"].as_str() {
                Some("performance") => Selection::Performance,
                Some("battery-saver") => Selection::BatterySaver,
                Some("custom") => Selection::Custom,
                _ => Selection::Balanced,
            },
            base_profile: stored["baseProfile"].as_str().and_then(profile),
            overrides: activity::BackgroundActivityOverrides {
                automatic_git_fetch_interval: millis("automaticGitFetchInterval"),
                provider_health_refresh_interval: millis("providerHealthRefreshInterval"),
                host_power_monitor_active_interval: millis("hostPowerMonitorActiveInterval"),
                host_power_monitor_idle_interval: millis("hostPowerMonitorIdleInterval"),
                pause_when_host_locked: flag("pauseWhenHostLocked"),
                pause_when_host_low_power: flag("pauseWhenHostLowPower"),
                pause_when_client_low_power: flag("pauseWhenClientLowPower"),
                pause_when_on_battery: flag("pauseWhenOnBattery"),
            },
        },
        background_activity_profile: settings["backgroundActivityProfile"]
            .as_str()
            .and_then(profile)
            .unwrap_or(balanced),
        automatic_git_fetch_interval: settings["automaticGitFetchInterval"]
            .as_f64()
            .unwrap_or(activity::DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL),
        provider_health_refresh_interval: settings["providerHealthRefreshInterval"]
            .as_f64()
            .unwrap_or(activity::DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL),
    }
}

fn seconds(millis: f64) -> u32 {
    (millis / 1_000.0).round().clamp(0.0, f64::from(u32::MAX)) as u32
}

/// The activity the server's settings come to.
pub fn background(settings: &Value) -> BackgroundActivity {
    let resolved = resolved(settings);
    BackgroundActivity {
        profile: profile_name(resolved.profile).to_owned(),
        mixed: false,
        git_fetch_seconds: seconds(resolved.automatic_git_fetch_interval),
        provider_health_seconds: seconds(resolved.provider_health_refresh_interval),
        active_host_power_seconds: seconds(resolved.host_power_monitor_active_interval),
        idle_host_power_seconds: seconds(resolved.host_power_monitor_idle_interval),
        advanced: activity::normalize_server_background_activity_settings(&stored(settings))
            .profile
            == activity::BackgroundActivityProfileSelection::Custom,
        pause_when_host_locked: resolved.pause_when_host_locked,
        pause_when_host_low_power: resolved.pause_when_host_low_power,
        pause_when_client_low_power: resolved.pause_when_client_low_power,
        pause_when_on_battery: resolved.pause_when_on_battery,
    }
}

/// The patch that goes back to a profile's own values.
pub fn profile_patch(name: &str) -> Value {
    json!({ "backgroundActivity": { "schemaVersion": 1, "profile": name, "overrides": {} } })
}

/// The patch for the controls of the page; the other overrides stay.
pub fn background_patch(settings: &Value, changes: &[(String, Value)]) -> Option<Value> {
    let mut overrides: Map<String, Value> = settings["backgroundActivity"]["overrides"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let mut patch = None;
    let mut changed = false;
    for (key, value) in changes {
        let field = match key.as_str() {
            "backgroundActivityProfile" => {
                patch = value.as_str().map(profile_patch);
                continue;
            }
            "sharedPolicy" => {
                let kept = if settings["backgroundActivity"]["profile"] == "custom" {
                    overrides.clone()
                } else {
                    Map::new()
                };
                patch = value.as_str().map(|profile| {
                    json!({ "backgroundActivity": {
                        "schemaVersion": 1,
                        "profile": "custom",
                        "baseProfile": profile,
                        "overrides": kept,
                    } })
                });
                continue;
            }
            "pauseWhenHostLocked"
            | "pauseWhenHostLowPower"
            | "pauseWhenClientLowPower"
            | "pauseWhenOnBattery" => {
                overrides.insert(key.clone(), value.clone());
                changed = true;
                continue;
            }
            "gitFetchIntervalSeconds" => "automaticGitFetchInterval",
            "providerHealthIntervalSeconds" => "providerHealthRefreshInterval",
            "activeHostPowerIntervalSeconds" => "hostPowerMonitorActiveInterval",
            "idleHostPowerIntervalSeconds" => "hostPowerMonitorIdleInterval",
            _ => continue,
        };
        if let Some(seconds) = value.as_u64() {
            overrides.insert(field.to_owned(), json!(seconds * 1_000));
            changed = true;
        }
    }
    if changed {
        return Some(json!({ "backgroundActivity": {
            "schemaVersion": 1,
            "profile": "custom",
            "baseProfile": profile_name(resolved(settings).profile),
            "overrides": overrides,
        } }));
    }
    patch
}
