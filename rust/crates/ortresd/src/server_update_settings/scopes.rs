//! `requiredScopesForSettingsUpdate` (apps/server/src/auth/RpcAuthorization.ts) and
//! `requiredScopesForServerSettingsPatch` (packages/contracts/src/settings.ts).

use serde_json::{Map, Value};

use crate::settings_secret_value::is_secret_reference;

const SETTINGS: &str = "settings:write";
const PROVIDERS: &str = "providers:manage";
const ACCESS: &str = "access:write";
const OPERATE: &str = "orchestration:operate";

/// The scopes an update needs, in the order Node checks them.
pub fn required(patch: &Map<String, Value>, mutates_instance: bool) -> Vec<&'static str> {
    if mutates_instance && patch.is_empty() {
        return vec![PROVIDERS];
    }
    let mut scopes = for_patch(patch);
    if mutates_instance && !scopes.contains(&PROVIDERS) {
        scopes.push(PROVIDERS);
    }
    scopes
}

fn for_patch(patch: &Map<String, Value>) -> Vec<&'static str> {
    let (mut providers, mut settings, mut access) = (false, false, false);
    for key in patch.keys() {
        match key.as_str() {
            "requireConnectDeviceApproval" | "enablePreviewTunnel" => access = true,
            "remoteTransportPolicy"
            | "e2eeMode"
            | "providers"
            | "providerInstances"
            | "usageLimitSources"
            | "inferenceServers"
            | "textGenerators"
            | "secretProviders" => {
                providers = true;
            }
            _ => settings = true,
        }
    }
    // A reference can name any secret the store holds; choosing where one goes is provider
    // authority.
    providers |= patch.values().any(contains_secret_reference);
    // Removing a secret provider also clears the settings fields that read from it.
    settings |= entries(patch, "secretProviders").any(Value::is_null);
    [
        (settings || (!providers && !access), SETTINGS),
        (providers, PROVIDERS),
        (access, ACCESS),
        (carries_project_scripts(patch), OPERATE),
    ]
    .into_iter()
    .filter_map(|(needed, scope)| needed.then_some(scope))
    .collect()
}

fn entries<'a>(patch: &'a Map<String, Value>, key: &str) -> impl Iterator<Item = &'a Value> {
    patch
        .get(key)
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(Map::values)
}

/// The host runs saved project scripts, some without anyone asking.
fn carries_project_scripts(patch: &Map<String, Value>) -> bool {
    patch.contains_key("defaultProjectScripts")
        || entries(patch, "projectScriptOverrides").any(|scripts| !scripts.is_null())
        || entries(patch, "projectSettingsOverrides")
            .any(|overrides| overrides.get("defaultProjectScripts").is_some())
}

fn contains_secret_reference(value: &Value) -> bool {
    match value {
        Value::Object(entries) => {
            is_secret_reference(value).is_some() || entries.values().any(contains_secret_reference)
        }
        Value::Array(items) => items.iter().any(contains_secret_reference),
        _ => false,
    }
}
