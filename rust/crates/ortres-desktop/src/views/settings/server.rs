//! The settings a server holds: what the view reads out of its config and what it sends back.
//! Ported from `resolveProviderInstanceEnabled` (contracts) and the provider switches of
//! `ProviderSettingsPanel.tsx`.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

pub const UPDATE_SETTINGS: &str = "server.updateSettings";

/// `DEFAULT_DISABLED_PROVIDER_DRIVERS`
const DEFAULT_DISABLED_DRIVERS: &[&str] = &[
    "cursor",
    "grok",
    "fx",
    "kiro",
    "muse",
    "pi",
    "omp",
    "opencode",
    "noname",
    "antigravity",
    "codex",
    "claudeAgent",
];

/// `PROVIDER_DISPLAY_NAMES`
fn driver_name(driver: &str) -> &str {
    match driver {
        "antigravity" => "Antigravity",
        "codex" => "Codex",
        "claudeAgent" => "Claude",
        "cursor" => "Cursor",
        "grok" => "Grok",
        "fx" => "fx",
        "kiro" => "Kiro",
        "muse" => "Muse Code",
        "acpRegistry" => "ACP Registry",
        "pi" => "Pi",
        "omp" => "OMP",
        "opencode" => "OpenCode",
        other => other,
    }
}

/// `resolveProviderInstanceEnabled`
fn resolve_enabled(instance: &Value) -> bool {
    let envelope = instance.get("enabled").and_then(Value::as_bool);
    let config = instance
        .get("config")
        .and_then(|config| config.get("enabled"))
        .and_then(Value::as_bool);
    if envelope == Some(false) || config == Some(false) {
        return false;
    }
    envelope.or(config).unwrap_or_else(|| {
        let driver = instance.get("driver").and_then(Value::as_str);
        !driver.is_some_and(|driver| DEFAULT_DISABLED_DRIVERS.contains(&driver))
    })
}

#[derive(Debug, PartialEq)]
pub struct ProviderRow {
    pub instance_id: String,
    pub name: String,
    pub enabled: bool,
    /// The stored instance, or the bare one a default slot starts from.
    instance: Value,
}

#[derive(Debug, Default, PartialEq)]
pub struct ServerRows {
    pub response_streaming: String,
    pub keep_awake: bool,
    pub providers: Vec<ProviderRow>,
}

/// What a control changes on the server.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    ResponseStreaming,
    KeepAwake,
    Provider(String),
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
}

impl ServerRows {
    /// `None` until the config holds settings.
    pub fn read(config: &Value) -> Option<Self> {
        let settings = config.get("settings")?;
        let empty = Map::new();
        let instances = settings
            .get("providerInstances")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let listed = config
            .get("providers")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let mut seen = BTreeSet::new();
        let mut providers = Vec::new();
        let ids = listed
            .iter()
            .filter_map(|provider| text(provider, "instanceId"))
            .chain(instances.keys().map(String::as_str));
        for id in ids {
            if !seen.insert(id) {
                continue;
            }
            let live = listed
                .iter()
                .find(|provider| text(provider, "instanceId") == Some(id));
            let stored = instances.get(id);
            let Some(driver) = stored
                .and_then(|instance| text(instance, "driver"))
                .or_else(|| live.and_then(|provider| text(provider, "driver")))
            else {
                continue;
            };
            let instance = stored
                .cloned()
                .unwrap_or_else(|| json!({ "driver": driver }));
            let name = stored
                .and_then(|instance| text(instance, "displayName"))
                .or_else(|| live.and_then(|provider| text(provider, "displayName")))
                .unwrap_or_else(|| driver_name(driver));
            providers.push(ProviderRow {
                instance_id: id.to_owned(),
                name: name.trim().to_owned(),
                enabled: resolve_enabled(&instance),
                instance,
            });
        }
        Some(Self {
            response_streaming: text(settings, "responseStreamingMode")
                .unwrap_or("paragraph")
                .to_owned(),
            keep_awake: settings
                .get("keepAwakeWhileAgentsWork")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            providers,
        })
    }

    pub fn value(&self, target: &Target) -> Option<Value> {
        match target {
            Target::ResponseStreaming => Some(json!(self.response_streaming)),
            Target::KeepAwake => Some(json!(self.keep_awake)),
            Target::Provider(id) => self
                .providers
                .iter()
                .find(|row| row.instance_id == *id)
                .map(|row| json!(row.enabled)),
        }
    }

    /// The `server.updateSettings` payload the web app sends for this change. `None` when the
    /// provider is gone.
    pub fn request(&self, target: &Target, value: &Value) -> Option<Value> {
        Some(match target {
            Target::ResponseStreaming => json!({ "patch": { "responseStreamingMode": value } }),
            Target::KeepAwake => json!({ "patch": { "keepAwakeWhileAgentsWork": value } }),
            Target::Provider(id) => {
                let row = self.providers.iter().find(|row| row.instance_id == *id)?;
                let mut instance = row.instance.clone();
                instance
                    .as_object_mut()?
                    .insert("enabled".to_owned(), value.clone());
                json!({
                    "patch": {},
                    "providerInstanceMutation": {
                        "operation": "upsert",
                        "instanceId": id,
                        "instance": instance,
                    },
                })
            }
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    fn config() -> Value {
        json!({
            "settings": {
                "responseStreamingMode": "turn",
                "keepAwakeWhileAgentsWork": false,
                "providerInstances": {
                    "work": {"driver": "codex", "displayName": "Work", "enabled": true,
                             "config": {"homePath": "/x"}},
                },
            },
            "providers": [
                {"instanceId": "codex", "driver": "codex"},
                {"instanceId": "work", "driver": "codex"},
            ],
        })
    }

    #[test]
    fn reads_the_defaults_and_the_stored_instances() {
        let rows = ServerRows::read(&config()).unwrap();
        assert_eq!(rows.response_streaming, "turn");
        assert!(!rows.keep_awake);
        let providers: Vec<_> = rows
            .providers
            .iter()
            .map(|row| (row.instance_id.as_str(), row.name.as_str(), row.enabled))
            .collect();
        // Codex is off until someone turns it on.
        assert_eq!(
            providers,
            [("codex", "Codex", false), ("work", "Work", true)]
        );
        assert_eq!(ServerRows::read(&json!({})), None);
    }

    #[test]
    fn a_config_flag_still_disables_an_instance() {
        assert!(!resolve_enabled(
            &json!({"driver": "x", "enabled": true, "config": {"enabled": false}})
        ));
        assert!(resolve_enabled(&json!({"driver": "acpRegistry"})));
    }

    #[test]
    fn turning_a_provider_off_keeps_the_rest_of_its_instance() {
        let rows = ServerRows::read(&config()).unwrap();
        let request = rows
            .request(&Target::Provider("work".into()), &json!(false))
            .unwrap();
        assert_eq!(
            request,
            json!({"patch": {}, "providerInstanceMutation": {"operation": "upsert",
                "instanceId": "work", "instance": {"driver": "codex", "displayName": "Work",
                "enabled": false, "config": {"homePath": "/x"}}}})
        );
        let request = rows
            .request(&Target::Provider("codex".into()), &json!(true))
            .unwrap();
        assert_eq!(
            request["providerInstanceMutation"]["instance"],
            json!({"driver": "codex", "enabled": true})
        );
        assert_eq!(
            rows.request(&Target::Provider("gone".into()), &json!(true)),
            None
        );
    }
}
