//! `resolveProviderInstanceTerminalEnvironment` of `terminal/Manager.ts`. The answer holds the
//! secrets of the instance: never log it.

use ortres_shared::host_process;
use serde_json::{Map, Value, json};

use super::{Answer, text};
use crate::provider::built_in_drivers::decode_claude_settings;
use crate::provider::codex_provider;
use crate::provider::drivers::claude_home::{
    ClaudeSettings, ProviderInstanceEnvironmentVariable, make_claude_environment,
    merge_provider_instance_environment,
};
use crate::provider::drivers::codex_home_layout::{CodexSettings, resolve_codex_home_layout};
use crate::provider::provider_instance_registry_hydration::derive_provider_instance_config_map;

/// A reference to a secret has no value here; only the provider itself gets it.
fn variable(variable: &Value) -> Option<ProviderInstanceEnvironmentVariable> {
    let value = variable["value"].as_str().map(str::to_owned);
    Some(ProviderInstanceEnvironmentVariable {
        name: variable["name"].as_str()?.to_owned(),
        value: value.filter(|_| variable.get("secret").is_none()),
        sensitive: variable["sensitive"] == true,
    })
}

pub fn answer(settings: Option<&Value>, input: &Value) -> Answer {
    let id = text(input, "providerInstanceId")?;
    let Some(settings) = settings else {
        return Ok(json!({ "error": {
            "_tag": "TerminalProviderEnvironmentError",
            "providerInstanceId": id,
            "cause": { "name": "Error", "message": "The server settings could not be read." },
        } }));
    };
    let instances = derive_provider_instance_config_map(settings);
    let Some(instance) = instances.get(id) else {
        return Ok(json!({ "error": {
            "_tag": "TerminalProviderInstanceNotFoundError",
            "providerInstanceId": id,
        } }));
    };
    let base = input["env"].as_object().into_iter().flatten();
    let base: Vec<(String, String)> = base
        .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
        .collect();
    let variables = instance["environment"].as_array();
    let variables: Option<Vec<_>> =
        variables.map(|variables| variables.iter().filter_map(variable).collect());
    let mut environment = merge_provider_instance_environment(variables.as_deref(), &base);
    let config = instance.get("config").filter(|config| !config.is_null());
    let config = config.cloned().unwrap_or_else(|| json!({}));
    match instance["driver"].as_str() {
        Some("codex") => {
            let settings = serde_json::from_value::<codex_provider::CodexSettings>(config);
            if let Ok(settings) = settings {
                let layout = resolve_codex_home_layout(
                    &CodexSettings {
                        home_path: settings.home_path,
                        shadow_home_path: settings.shadow_home_path,
                    },
                    &host_process::home_directory(),
                );
                if let Some(home) = layout.effective_home_path {
                    environment.retain(|(name, _)| name != "CODEX_HOME");
                    environment.push(("CODEX_HOME".to_owned(), home));
                }
            }
        }
        Some("claudeAgent") => {
            if let Ok(settings) = decode_claude_settings(&config) {
                let settings = ClaudeSettings {
                    binary_path: settings.binary_path,
                    home_path: settings.home_path,
                };
                environment = make_claude_environment(&settings, &environment);
            }
        }
        _ => {}
    }
    let environment: Map<String, Value> = environment
        .into_iter()
        .map(|(name, value)| (name, value.into()))
        .collect();
    Ok(json!({ "env": environment }))
}
