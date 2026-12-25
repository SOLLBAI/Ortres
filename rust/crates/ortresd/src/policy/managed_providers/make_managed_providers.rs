#![allow(dead_code)]

//! Port of `apps/server/src/policy/managedProviders.ts` lines 308–628: `makeManagedProviders`.
//!
//! TypeScript caches `applyLimits` by the identity of the settings object. JSON values have none,
//! so here every call computes the overlay.

use std::collections::HashSet;

use indexmap::IndexMap;
use ortres_shared::server_settings::resolve_provider_instance_enabled;
use serde_json::{Map, Value, json};

use super::{
    DriverRule, EnvironmentRule, KNOWN_DRIVERS, LAUNCH_CONFIG_FIELDS, ManagedProviders,
    ProviderWriteVerdict, VariableKey, config_record, config_value, envelope_of, environment_of,
    home_variable, label_for, name_of, overlay_instance, pin_bypass_fields, pinned_fields,
    same_value, same_variable,
};
use crate::managed_settings::RuntimeMode;
use crate::provider::provider_registry::probe::default_instance_id_for_driver;

#[cfg(test)]
#[path = "make_managed_providers_tests.rs"]
mod make_managed_providers_tests;

/// The dot path of the locked field a write would change.
struct Locked(String);

/// `makeManagedProviders`: the overlay for `limits.providers` and `limits.maxRuntimeMode`, or why
/// it cannot be enforced. A ceiling takes each driver's launch fields and its whole `environment`,
/// which can carry `CLAUDE_CONFIG_DIR`, `PATH`, or `NODE_OPTIONS`; a deny list would miss the next
/// one.
///
/// `limits` is a decoded `ManagedProviderLimits`, and `platform` a `NodeJS.Platform`.
pub fn make_managed_providers(
    limits: &Value,
    max_runtime_mode: Option<RuntimeMode>,
    platform: &str,
) -> Result<ManagedProviders, String> {
    let variable_key = VariableKey {
        ignores_case: platform == "win32",
    };
    let allowed: Option<Vec<&str>> = limits
        .get("allowedDrivers")
        .and_then(Value::as_array)
        .map(|drivers| drivers.iter().filter_map(Value::as_str).collect());
    for driver in allowed.iter().flatten() {
        if !KNOWN_DRIVERS.contains_key(*driver) {
            return Err(format!(
                "\"{driver}\" in allowedDrivers is not a known provider"
            ));
        }
    }
    let mut pins: IndexMap<&str, &Value> = IndexMap::new();
    let instances = limits.get("instances").and_then(Value::as_object);
    for (driver, pin) in instances.into_iter().flatten() {
        let Some(known) = KNOWN_DRIVERS.get(driver) else {
            return Err(format!("\"{driver}\" in instances is not a known provider"));
        };
        let unsupported = pinned_fields(pin)
            .into_iter()
            .find(|field| !known.config_fields.contains(*field));
        if let Some(unsupported) = unsupported {
            return Err(format!(
                "the {} provider has no {unsupported} setting",
                known.label
            ));
        }
        let mut names = HashSet::new();
        let repeats = environment_of(Some(pin))
            .iter()
            .any(|variable| !names.insert(variable_key.named(variable)));
        if repeats {
            return Err(format!("instances.{driver}.environment repeats a variable"));
        }
        pins.insert(driver, pin);
    }

    let mut rules = IndexMap::new();
    for (driver, known) in KNOWN_DRIVERS.iter() {
        let pin = pins.get(driver.as_str()).copied();
        let bypasses = pin_bypass_fields(driver).iter().map(|(field, _)| *field);
        if max_runtime_mode.is_some() {
            let mut config: Vec<&'static str> = LAUNCH_CONFIG_FIELDS
                .into_iter()
                .filter(|field| known.config_fields.contains(*field))
                .collect();
            config.extend(bypasses.filter(|_| pin.is_some()));
            let rule = DriverRule {
                pin: pin.cloned(),
                config,
                fill: Vec::new(),
                environment: EnvironmentRule::All,
            };
            rules.insert(driver.clone(), rule);
        } else if let Some(pin) = pin {
            let locked = pin["locked"] == true;
            let mut config = Vec::new();
            if locked {
                config = pinned_fields(pin);
                config.extend(bypasses);
                // A home path setting rewrites the provider's home variable at launch, so a lock
                // on that variable owns the setting too.
                if let Some((variable, fields)) = home_variable(driver)
                    && environment_of(Some(pin))
                        .iter()
                        .any(|pinned| variable_key.named(pinned) == variable_key.of(variable))
                {
                    config.extend(fields);
                }
            }
            let rule = DriverRule {
                pin: Some(pin.clone()),
                config,
                fill: if locked {
                    Vec::new()
                } else {
                    pinned_fields(pin)
                },
                environment: if locked {
                    EnvironmentRule::Locked
                } else {
                    EnvironmentRule::Fill
                },
            };
            rules.insert(driver.clone(), rule);
        }
    }

    Ok(ManagedProviders {
        allowed: allowed.map(|drivers| drivers.into_iter().map(str::to_owned).collect()),
        pinned_drivers: pins.keys().map(|driver| (*driver).to_owned()).collect(),
        locked_instance_fields: locked_instance_fields(&rules),
        rules,
        variable_key,
    })
}

/// `lockedInstanceFields`.
fn locked_instance_fields(rules: &IndexMap<String, DriverRule>) -> Map<String, Value> {
    rules
        .iter()
        .filter_map(|(driver, rule)| {
            let mut fields: Vec<String> = rule
                .config
                .iter()
                .map(|field| format!("config.{field}"))
                .collect();
            match rule.environment {
                EnvironmentRule::All => fields.push("environment".to_owned()),
                EnvironmentRule::Locked => fields.extend(
                    rule.pinned_variables()
                        .iter()
                        .map(|variable| format!("environment.{}", name_of(variable))),
                ),
                EnvironmentRule::Fill => {}
            }
            (!fields.is_empty()).then(|| (driver.clone(), json!(fields)))
        })
        .collect()
}

fn driver_of(instance: &Value) -> &str {
    instance["driver"].as_str().unwrap_or_default()
}

fn entries<'a>(settings: &'a Value, key: &str) -> impl Iterator<Item = (&'a String, &'a Value)> {
    settings
        .get(key)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
}

/// `vetEnvironment`: vet the environment a client sent. Pinned values it echoes back are dropped;
/// anything else the administrator owns must match what is stored. Returns the environment to
/// store.
fn vet_environment(
    instance_id: &str,
    stored: Option<&Value>,
    next: &Value,
    rule: &DriverRule,
    variable_key: VariableKey,
) -> Result<Vec<Value>, Locked> {
    let pinned = rule.pinned_variables();
    let stored_environment = environment_of(stored);
    let echoed = |variable: &Value| {
        variable["sensitive"] != true
            && pinned
                .iter()
                .any(|pin| pin["name"] == variable["name"] && pin["value"] == variable["value"])
    };
    if rule.environment == EnvironmentRule::All {
        // Only the pinned variables were shown, so the user's own stay as stored.
        let stored_unchanged = |variable: &Value| {
            stored_environment
                .iter()
                .any(|existing| same_variable(Some(variable), Some(existing)))
        };
        let changed = environment_of(Some(next))
            .iter()
            .any(|variable| !echoed(variable) && !stored_unchanged(variable));
        return if changed {
            Err(Locked(format!(
                "providerInstances.{instance_id}.environment"
            )))
        } else {
            Ok(stored_environment.to_vec())
        };
    }
    let mut environment = environment_of(Some(next)).to_vec();
    for variable in pinned {
        let key = variable_key.named(variable);
        let is_named = |existing: &&Value| variable_key.named(existing) == key;
        let sent = environment.iter().find(is_named);
        let kept = stored_environment.iter().find(is_named);
        if sent.is_some_and(echoed) || same_variable(sent, kept) {
            // Put the user's own entries back where it was sent, or drop the echoed policy value.
            let mut stored_entries = Some(stored_environment.iter().filter(is_named).cloned());
            environment = environment
                .iter()
                .flat_map(|existing| {
                    if is_named(&existing) {
                        stored_entries.take().into_iter().flatten().collect()
                    } else {
                        vec![existing.clone()]
                    }
                })
                .collect();
        } else if rule.environment == EnvironmentRule::Locked {
            return Err(Locked(format!(
                "providerInstances.{instance_id}.environment.{}",
                name_of(variable)
            )));
        }
    }
    // The client never saw a launch override the lock hides, so keep the stored one.
    if rule.config.contains(&"launchArgs") {
        let overrides = variable_key.overrides();
        environment.retain(|variable| !overrides.contains(&variable_key.named(variable)));
        environment.extend(
            stored_environment
                .iter()
                .filter(|variable| overrides.contains(&variable_key.named(variable)))
                .cloned(),
        );
    }
    Ok(environment)
}

/// `vetInstance`. `None` leaves a default instance implicit.
fn vet_instance(
    instance_id: &str,
    stored: Option<&Value>,
    next: &Value,
    rule: &DriverRule,
    variable_key: VariableKey,
) -> Result<Option<Value>, Locked> {
    let mut config = config_record(Some(next));
    let stored_config = config_record(stored);
    let harmless = pin_bypass_fields(driver_of(next));
    for field in rule.config.iter().chain(&rule.fill) {
        let value = config_value(Some(next), field);
        let stored_value = config_value(stored, field);
        let is_harmless = harmless
            .iter()
            .any(|(name, held)| name == field && value.is_some_and(|value| value == held));
        if same_value(value, rule.pinned_value(field))
            || same_value(value, stored_value)
            || is_harmless
        {
            match stored_config.get(*field) {
                Some(kept) if stored_value.is_some() => {
                    config.insert((*field).to_owned(), kept.clone());
                }
                _ => {
                    config.shift_remove(*field);
                }
            }
        } else if rule.config.contains(field) {
            return Err(Locked(format!(
                "providerInstances.{instance_id}.config.{field}"
            )));
        }
    }
    let environment = vet_environment(instance_id, stored, next, rule, variable_key)?;
    let mut kept = envelope_of(next);
    if !config.is_empty() || stored.is_some_and(|stored| stored.get("config").is_some()) {
        kept.insert("config".to_owned(), Value::Object(config));
    }
    if !environment.is_empty() {
        kept.insert("environment".to_owned(), Value::Array(environment));
    }
    // A default instance the client echoed back with only pinned values stays implicit.
    let echoed_default = stored.is_none()
        && instance_id == default_instance_id_for_driver(driver_of(next))
        && kept.len() == 1;
    Ok((!echoed_default).then_some(Value::Object(kept)))
}

impl ManagedProviders {
    /// `isDriverAllowed`.
    pub fn is_driver_allowed(&self, driver: &str) -> bool {
        self.allowed
            .as_ref()
            .is_none_or(|allowed| allowed.contains(driver))
    }

    /// `allowedSelection`.
    fn allowed_selection(&self, settings: &Value, selection: Option<&Value>) -> bool {
        let instance_id = selection.and_then(|selection| selection.get("instanceId")?.as_str());
        instance_id.is_none_or(|instance_id| {
            let driver = settings["providerInstances"]
                .get(instance_id)
                .map_or(instance_id, driver_of);
            self.is_driver_allowed(driver)
        })
    }

    /// `applyLimits`: lay pinned fields over every instance of a pinned driver, its default
    /// instance included.
    pub fn apply_limits(&self, settings: &Value) -> Value {
        let mut result = settings.clone();
        let mut provider_instances = settings["providerInstances"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        // Default instances exist without a settings entry until the user edits one; pin them too.
        for driver in &self.pinned_drivers {
            if KNOWN_DRIVERS
                .get(driver)
                .is_some_and(|known| !known.has_default_instance)
            {
                continue;
            }
            provider_instances
                .entry(default_instance_id_for_driver(driver))
                .or_insert_with(|| json!({ "driver": driver }));
        }
        for instance in provider_instances.values_mut() {
            if let Some(rule) = self.rules.get(driver_of(instance)) {
                *instance = overlay_instance(instance, rule, self.variable_key);
            }
        }
        result["providerInstances"] = Value::Object(provider_instances);
        // An allow-list names agent drivers; text generators would send code to any other API.
        if self.allowed.is_some() {
            result["textGenerators"] = json!({});
        }
        // A cleared selection falls back to the text generation model, which is resolved
        // afterwards.
        for key in [
            "sourceControlWriterModelSelection",
            "reviewGuideModelSelection",
        ] {
            if !self.allowed_selection(settings, settings.get(key)) {
                result[key] = Value::Null;
            }
        }
        result
    }

    /// `vetWrite`: vet a write from stored `current` to `next`. Refuses enabling a disallowed
    /// driver and moving a locked field off its pinned value. Pinned values a client sends back
    /// are dropped, so the user's own values return once the policy is gone.
    pub fn vet_write(&self, current: &Value, next: &Value) -> ProviderWriteVerdict {
        let mut provider_instances = Map::new();
        for (instance_id, instance) in entries(next, "providerInstances") {
            let driver = driver_of(instance);
            let stored = current["providerInstances"].get(instance_id);
            // Clients echo instances with policy fields laid over them, so compare only whether it
            // runs. A driver's default instance runs before it is configured.
            let was_enabled = match stored {
                Some(stored) => {
                    driver_of(stored) == driver && resolve_provider_instance_enabled(stored)
                }
                None => instance_id == default_instance_id_for_driver(driver),
            };
            if !self.is_driver_allowed(driver)
                && resolve_provider_instance_enabled(instance)
                && !was_enabled
            {
                return ProviderWriteVerdict::Disallowed {
                    instance_id: instance_id.clone(),
                    label: label_for(driver).to_owned(),
                };
            }
            let Some(rule) = self.rules.get(driver) else {
                provider_instances.insert(instance_id.clone(), instance.clone());
                continue;
            };
            let stored = stored.filter(|stored| driver_of(stored) == driver);
            match vet_instance(instance_id, stored, instance, rule, self.variable_key) {
                Err(Locked(path)) => return ProviderWriteVerdict::Locked { path },
                Ok(Some(kept)) => {
                    provider_instances.insert(instance_id.clone(), kept);
                }
                Ok(None) => {}
            }
        }
        // A project can switch an instance on for itself; that is enabling it too.
        for (project_id, overrides) in entries(next, "projectSettingsOverrides") {
            let stored_overrides =
                &current["projectSettingsOverrides"][project_id]["providerInstances"];
            for (instance_id, instance) in entries(overrides, "providerInstances") {
                let driver = next["providerInstances"]
                    .get(instance_id)
                    .map_or(instance_id.as_str(), driver_of);
                if instance["enabled"] == true
                    && stored_overrides[instance_id]["enabled"] != true
                    && !self.is_driver_allowed(driver)
                {
                    return ProviderWriteVerdict::Disallowed {
                        instance_id: instance_id.clone(),
                        label: label_for(driver).to_owned(),
                    };
                }
            }
        }
        let mut settings = next.clone();
        settings["providerInstances"] = Value::Object(provider_instances);
        ProviderWriteVerdict::Allowed { settings }
    }
}
