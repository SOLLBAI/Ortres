#![allow(dead_code)]

//! Ported from `packages/provider-core/src/server/instanceEnvironment.ts`.

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderInstanceEnvironmentVariable {
    pub name: String,
    pub value: Option<String>,
    pub sensitive: bool,
}

fn expand_home_variable(name: &str, value: &str, home: &str) -> String {
    // Only CODEX_HOME, CLAUDE_CONFIG_DIR, GROK_HOME are expanded per TS logic
    const EXPANDABLE: &[&str] = &["CODEX_HOME", "CLAUDE_CONFIG_DIR", "GROK_HOME"];
    let upper_name = name.to_uppercase();
    if !EXPANDABLE.iter().any(|n| *n == upper_name) {
        return value.to_string();
    }
    if value.starts_with("~/") || value.starts_with("~\\") {
        // Simple tilde expansion using home
        let tail = &value[2..];
        if home.is_empty() {
            value.to_string()
        } else {
            format!("{}/{}", home.trim_end_matches('/'), tail)
        }
    } else if value.starts_with('~') && value.len() > 1 {
        // Handle ~\ case
        if value.starts_with("~\\") || value.starts_with("~/") {
            let tail = &value[2..];
            format!("{}/{}", home, tail)
        } else {
            value.to_string()
        }
    } else {
        value.to_string()
    }
}

fn is_path_segment_under_app_dir(segment: &str, app_dir: &str) -> bool {
    segment == app_dir || segment.starts_with(&format!("{}/", app_dir))
}

fn strip_app_image_runtime_env(base_env: &HashMap<String, String>) -> HashMap<String, String> {
    if !base_env.contains_key("APPIMAGE") && !base_env.contains_key("APPDIR") {
        return base_env.clone();
    }
    let mut scrubbed = base_env.clone();
    for key in ["APPIMAGE", "APPDIR", "ARGV0", "OWD"] {
        scrubbed.remove(key);
    }
    let app_dir_raw = base_env.get("APPDIR").map(|s| s.as_str()).unwrap_or("");
    let app_dir = app_dir_raw.trim_end_matches('/').to_string();
    if app_dir.is_empty() {
        return scrubbed;
    }

    let separators: [(&str, bool); 4] = [
        ("PATH", false),
        ("LD_LIBRARY_PATH", true),
        ("XDG_DATA_DIRS", false),
        ("GSETTINGS_SCHEMA_DIR", false),
    ];

    for (key, is_ld) in separators {
        let Some(value) = scrubbed.get(key).cloned() else {
            continue;
        };
        let segments: Vec<&str> = if is_ld {
            value.split([':', ';']).collect()
        } else {
            value.split(':').collect()
        };
        let kept: Vec<&str> = segments
            .iter()
            .copied()
            .filter(|seg| !is_path_segment_under_app_dir(seg, &app_dir))
            .collect();
        if kept.len() == segments.len() {
            continue;
        }
        if kept.is_empty() {
            scrubbed.remove(key);
        } else if kept.len() == 1 && kept[0].is_empty() {
            scrubbed.insert(key.to_string(), ":".to_string());
        } else {
            scrubbed.insert(key.to_string(), kept.join(":"));
        }
    }

    scrubbed
}

pub fn merge_provider_instance_environment(
    environment: Option<&[ProviderInstanceEnvironmentVariable]>,
    base_env: &HashMap<String, String>,
    home: &str,
    platform: &str,
) -> HashMap<String, String> {
    let mut next = strip_app_image_runtime_env(base_env);
    let Some(env_vars) = environment else {
        return next;
    };
    if env_vars.is_empty() {
        return next;
    }
    let is_windows = platform == "win32";
    for var in env_vars {
        let Some(value) = &var.value else {
            continue;
        };
        let name = if is_windows {
            var.name.to_uppercase()
        } else {
            var.name.clone()
        };
        if is_windows {
            // Remove any existing key case-insensitively
            let keys_to_remove: Vec<String> = next
                .keys()
                .filter(|k| k.to_uppercase() == name)
                .cloned()
                .collect();
            for k in keys_to_remove {
                next.remove(&k);
            }
        }
        let expanded = expand_home_variable(&var.name, value, home);
        next.insert(name, expanded);
    }
    next
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::collections::HashMap;

    fn var(name: &str, value: Option<&str>) -> ProviderInstanceEnvironmentVariable {
        ProviderInstanceEnvironmentVariable {
            name: name.to_string(),
            value: value.map(|s| s.to_string()),
            sensitive: false,
        }
    }

    #[test]
    fn expands_configured_provider_homes() {
        let base = HashMap::from([
            ("CODEX_HOME".to_string(), "~/.inherited-codex".to_string()),
            (
                "CLAUDE_CONFIG_DIR".to_string(),
                "~/.inherited-claude".to_string(),
            ),
            ("GROK_HOME".to_string(), "~/.inherited-grok".to_string()),
        ]);
        let env = vec![
            var("CODEX_HOME", Some("~/.account")),
            var("CLAUDE_CONFIG_DIR", Some("~/.account")),
            var("GROK_HOME", Some("~/.account")),
            var("CUSTOM_VALUE", Some("~/.account")),
        ];
        let merged = merge_provider_instance_environment(Some(&env), &base, "/home/ada", "linux");
        assert_eq!(merged.get("CODEX_HOME").unwrap(), "/home/ada/.account");
        assert_eq!(
            merged.get("CLAUDE_CONFIG_DIR").unwrap(),
            "/home/ada/.account"
        );
        assert_eq!(merged.get("GROK_HOME").unwrap(), "/home/ada/.account");
        // CUSTOM_VALUE not expanded
        assert_eq!(merged.get("CUSTOM_VALUE").unwrap(), "~/.account");
    }

    #[test]
    fn leaves_inherited_provider_homes_unchanged() {
        let base = HashMap::from([
            ("CODEX_HOME".to_string(), "~/.codex".to_string()),
            ("CLAUDE_CONFIG_DIR".to_string(), "~\\.claude".to_string()),
        ]);
        let env = vec![var("CUSTOM_VALUE", Some("~/.custom"))];
        let merged = merge_provider_instance_environment(Some(&env), &base, "/home/ada", "linux");
        assert_eq!(merged.get("CODEX_HOME").unwrap(), "~/.codex");
        assert_eq!(merged.get("CUSTOM_VALUE").unwrap(), "~/.custom");
    }

    #[test]
    fn overrides_and_preserves_empty() {
        let base = HashMap::from([
            ("ANTHROPIC_API_KEY".to_string(), "inherited".to_string()),
            ("OPENAI_API_KEY".to_string(), "inherited".to_string()),
            ("PATH".to_string(), "/bin".to_string()),
        ]);
        let env = vec![
            var("OPENROUTER_API_KEY", Some("sk-or-test")),
            var("ANTHROPIC_API_KEY", Some("")),
            var("OPENAI_API_KEY", None),
        ];
        let merged = merge_provider_instance_environment(Some(&env), &base, "/home/ada", "linux");
        assert_eq!(merged.get("OPENROUTER_API_KEY").unwrap(), "sk-or-test");
        assert_eq!(merged.get("ANTHROPIC_API_KEY").unwrap(), "");
        assert_eq!(merged.get("OPENAI_API_KEY").unwrap(), "inherited");
    }

    #[test]
    fn replaces_spelling_on_windows() {
        let base = HashMap::from([
            ("HTTPS_PROXY".to_string(), "http://mine".to_string()),
            ("PATH".to_string(), "/bin".to_string()),
        ]);
        let env = vec![var("Https_Proxy", Some("http://gateway"))];
        let merged_win = merge_provider_instance_environment(Some(&env), &base, "", "win32");
        assert_eq!(merged_win.get("HTTPS_PROXY").unwrap(), "http://gateway");
        assert!(!merged_win.contains_key("Https_Proxy"));

        let merged_linux = merge_provider_instance_environment(Some(&env), &base, "", "linux");
        assert_eq!(merged_linux.get("HTTPS_PROXY").unwrap(), "http://mine");
        assert_eq!(merged_linux.get("Https_Proxy").unwrap(), "http://gateway");
    }
}
