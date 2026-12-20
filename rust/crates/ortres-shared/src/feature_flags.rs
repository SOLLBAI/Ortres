//! Feature flags, ported from `packages/shared/src/FeatureFlags.ts`.

use std::collections::HashMap;

use crate::host_process;
use crate::js_text::js_trim;

/// One comma-separated list, such as `tanstack_source,github_app_client_id=Iv23…`. A bare name
/// turns a flag on. Read once when the server starts; changing it takes a restart.
pub const VARIABLE: &str = "ORTRES_FEATURE_FLAGS";

/// `FeatureFlagValues`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureFlagValues {
    pub secret_providers: bool,
    pub tanstack_source: bool,
    /// The public client ID of the T3 Code for GitHub app; unset turns its sign-in off.
    pub github_app_client_id: Option<String>,
}

/// `FeatureFlags` context service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureFlags(pub FeatureFlagValues);

struct ConfigError;

fn parse_boolean(value: Option<&str>) -> Result<bool, ConfigError> {
    match value {
        None | Some("") => Ok(false),
        Some("true" | "yes" | "on" | "1" | "y") => Ok(true),
        Some("false" | "no" | "off" | "0" | "n") => Ok(false),
        Some(_) => Err(ConfigError),
    }
}

/// `config`: the three flags read from a provider record.
fn config(record: &HashMap<String, String>) -> Result<FeatureFlagValues, ConfigError> {
    let secret_providers = parse_boolean(record.get("secret_providers").map(String::as_str))?;
    let tanstack_source = parse_boolean(record.get("tanstack_source").map(String::as_str))?;
    let github_app_client_id = match record.get("github_app_client_id").map(String::as_str) {
        None | Some("") => None,
        Some(value) => Some(value.to_owned()),
    };
    Ok(FeatureFlagValues {
        secret_providers,
        tanstack_source,
        github_app_client_id,
    })
}

/// The `name=value` pairs of a flags list, with a bare name read as `true`.
fn parse_list(list: Option<&str>) -> HashMap<String, String> {
    let mut record: HashMap<String, String> = HashMap::new();
    for entry in list.unwrap_or("").split(',') {
        let (name, value) = match entry.split_once('=') {
            Some((name, value)) => (js_trim(name), js_trim(value)),
            None => (js_trim(entry), "true"),
        };
        if name.is_empty() {
            continue;
        }
        record.insert(name.to_owned(), value.to_owned());
    }
    record
}

fn parse(record: &HashMap<String, String>) -> Result<FeatureFlagValues, ConfigError> {
    config(record)
}

/// `resolve`: an invalid list logs a warning and turns every flag off.
pub fn resolve(list: Option<&str>) -> FeatureFlagValues {
    match parse(&parse_list(list)) {
        Ok(values) => values,
        Err(ConfigError) => match parse(&HashMap::new()) {
            Ok(values) => values,
            Err(ConfigError) => FeatureFlagValues {
                secret_providers: false,
                tanstack_source: false,
                github_app_client_id: None,
            },
        },
    }
}

/// `layer`: resolve flags from `ORTRES_FEATURE_FLAGS` in the host environment.
pub fn layer(env: &host_process::Environment) -> FeatureFlags {
    let value = env
        .iter()
        .find(|(name, _)| name == VARIABLE)
        .and_then(|(_, value)| value.as_deref());
    FeatureFlags(resolve(value))
}

/// `layerTest`: defaults plus the given `Partial<FeatureFlagValues>` fields.
pub fn layer_test(
    secret_providers: Option<bool>,
    tanstack_source: Option<bool>,
    github_app_client_id: Option<Option<String>>,
) -> FeatureFlags {
    let mut values = resolve(None);
    if let Some(secret_providers) = secret_providers {
        values.secret_providers = secret_providers;
    }
    if let Some(tanstack_source) = tanstack_source {
        values.tanstack_source = tanstack_source;
    }
    if let Some(github_app_client_id) = github_app_client_id {
        values.github_app_client_id = github_app_client_id;
    }
    FeatureFlags(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_ortres_feature_flags_lists() {
        let defaults = FeatureFlagValues {
            secret_providers: false,
            tanstack_source: false,
            github_app_client_id: None,
        };
        let cases: Vec<(Option<&str>, FeatureFlagValues)> = vec![
            (None, defaults.clone()),
            (
                Some(" tanstack_source , secret_providers=1 "),
                FeatureFlagValues {
                    tanstack_source: true,
                    secret_providers: true,
                    ..defaults.clone()
                },
            ),
            (
                Some("tanstack_source=0,github_app_client_id=Iv23=x"),
                FeatureFlagValues {
                    github_app_client_id: Some("Iv23=x".to_owned()),
                    ..defaults.clone()
                },
            ),
            (
                Some("tanstack_source,typo_flag"),
                FeatureFlagValues {
                    tanstack_source: true,
                    ..defaults.clone()
                },
            ),
            // One bad value turns every flag off rather than failing startup.
            (
                Some("tanstack_source,secret_providers=maybe"),
                defaults.clone(),
            ),
        ];
        for (list, expected) in cases {
            assert_eq!(resolve(list), expected);
        }
    }
}
