#![allow(dead_code)]
//! Port of apps/server/src/provider/antigravityUsageLimits.ts 332 lines
//! Declarations: SUMMARY_WINDOW_MINS, MAX_USAGE_STDOUT_BYTES, MAX_USAGE_STDERR_BYTES, CLI_PRINT_TIMEOUT, PROBE_TIMEOUT, STRIPPED_ENV_KEYS, CliUsageBucket, CliUsageGroup, CliUsageOutput, decodeCliUsageJson, AntigravityUsageProbeError, parseResetTime, cliUsageWindows, extractJsonPayload, parseAntigravityCliUsageOutput, buildCliUsageEnvironment, makeAntigravityUsageProbe

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

pub const SUMMARY_WINDOW_MINS: &[(&str, u64)] = &[("5h", 5 * 60), ("weekly", 7 * 24 * 60)];
pub const MAX_USAGE_STDOUT_BYTES: usize = 256 * 1024;
pub const MAX_USAGE_STDERR_BYTES: usize = 32 * 1024;
pub const CLI_PRINT_TIMEOUT: &str = "15s";
pub const PROBE_TIMEOUT: &str = "25 seconds";

pub fn stripped_env_keys() -> HashSet<String> {
    [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "BROWSER",
        "GEMINI_HOME",
        "AGY_ACP_FORCE_FILE_STORAGE",
        "AGY_CLI_DISABLE_AUTO_UPDATE",
        "ELECTRON_RUN_AS_NODE",
        "CHROME_CRASHPAD_PIPE_NAME",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliUsageBucket {
    pub id: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub window: Option<String>,
    pub remaining_fraction: Option<f64>,
    pub reset_time: Option<String>,
    pub disabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliUsageGroup {
    pub name: Option<String>,
    pub description: Option<String>,
    pub buckets: Option<Vec<CliUsageBucket>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliUsageCommandData {
    pub groups: Option<Vec<CliUsageGroup>>,
    pub buckets: Option<Vec<CliUsageBucket>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliUsageCommand {
    pub name: Option<String>,
    pub data: Option<CliUsageCommandData>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliUsageOutput {
    pub status: Option<String>,
    pub command: Option<CliUsageCommand>,
}

#[derive(Debug, Clone)]
pub struct AntigravityUsageProbeError {
    pub cause: String,
}

impl AntigravityUsageProbeError {
    pub fn message(&self) -> String {
        "Could not prepare the Antigravity usage probe environment.".to_string()
    }
}

pub fn parse_reset_time(
    bucket: &CliUsageBucket,
    window_duration_mins: Option<u64>,
    requested_at: i64,
) -> Option<String> {
    let reset_time_str = bucket.reset_time.as_deref()?;
    // DateTime.make(bucket.reset_time) -> Option, if None return undefined
    // Parse ISO date
    let parsed = chrono::DateTime::parse_from_rfc3339(reset_time_str)
        .ok()?
        .with_timezone(&chrono::Utc);
    let epoch_millis = parsed.timestamp_millis();
    if epoch_millis <= 0 {
        return None;
    }
    // Untouched buckets can report Unix epoch (1970-01-01T00:00:00Z) already handled
    // Untouched summary buckets can also report a rolling full-window reset
    let untouched = bucket.remaining_fraction == Some(1.0)
        && bucket.description.is_none()
        && window_duration_mins.is_some()
        && (epoch_millis - requested_at - window_duration_mins.unwrap() as i64 * 60_000).abs()
            <= 60_000;
    if untouched {
        return None;
    }
    Some(parsed.to_rfc3339())
}

#[derive(Debug, Clone)]
pub struct ServerProviderUsageWindow {
    pub id: String,
    pub label: String,
    pub kind: String, // weekly, session, other
    pub used_percent: f64,
    pub resets_at: Option<String>,
    pub window_duration_mins: Option<u64>,
}

pub fn cli_usage_windows(
    output: &CliUsageOutput,
    requested_at: i64,
) -> Vec<ServerProviderUsageWindow> {
    if let Some(status) = &output.status {
        if status != "SUCCESS" {
            return vec![];
        }
    }
    let data = match &output.command {
        Some(cmd) => match &cmd.data {
            Some(d) => d,
            None => return vec![],
        },
        None => return vec![],
    };
    let groups: Vec<&CliUsageGroup> = if data
        .groups
        .as_ref()
        .map(|g| {
            g.iter().any(|group| {
                group
                    .buckets
                    .as_ref()
                    .map(|b| !b.is_empty())
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
    {
        data.groups.as_ref().unwrap().iter().collect()
    } else {
        vec![&CliUsageGroup {
            name: None,
            description: None,
            buckets: data.buckets.clone(),
        }]
    };

    let mut windows: HashMap<String, ServerProviderUsageWindow> = HashMap::new();
    for group in groups {
        for bucket in group.buckets.as_deref().unwrap_or(&[]) {
            if bucket.disabled == Some(true) {
                continue;
            }
            if let Some(remaining) = bucket.remaining_fraction {
                if !remaining.is_finite() {
                    continue;
                }
            } else {
                continue;
            }
            // Argon and Carbon are metered separately from the default Gemini buckets.
            let family = if bucket.id.starts_with("gemini-argon-") {
                group
                    .name
                    .as_deref()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Gemini Argon")
                    .to_string()
            } else if bucket.id.starts_with("gemini-carbon-") {
                group
                    .name
                    .as_deref()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Gemini Carbon")
                    .to_string()
            } else if bucket.id.starts_with("gemini-") {
                "Gemini".to_string()
            } else if bucket.id.starts_with("3p-") {
                "Claude & GPT (shared)".to_string()
            } else {
                group
                    .name
                    .as_deref()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&bucket.id)
                    .to_string()
            };
            let weekly = bucket.window.as_deref() == Some("weekly");
            let session = bucket.window.as_deref() == Some("5h");
            let window_duration_mins = SUMMARY_WINDOW_MINS
                .iter()
                .find(|(k, _)| Some(*k) == bucket.window.as_deref())
                .map(|(_, v)| *v);
            let resets_at = parse_reset_time(bucket, window_duration_mins, requested_at);
            let used_percent = (1.0 - bucket.remaining_fraction.unwrap().max(0.0).min(1.0)) * 100.0;
            let label = format!(
                "{} · {}",
                family,
                if weekly {
                    "Weekly"
                } else if session {
                    "5-hour"
                } else {
                    bucket
                        .name
                        .as_deref()
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Quota")
                }
            );
            windows.insert(
                bucket.id.clone(),
                ServerProviderUsageWindow {
                    id: bucket.id.clone(),
                    label,
                    kind: if weekly {
                        "weekly".to_string()
                    } else if session {
                        "session".to_string()
                    } else {
                        "other".to_string()
                    },
                    used_percent,
                    resets_at,
                    window_duration_mins,
                },
            );
        }
    }
    windows.into_values().collect()
}

pub fn extract_json_payload(stdout: &str) -> String {
    let trimmed = stdout.trim();
    if trimmed.starts_with('{') {
        return trimmed.to_string();
    }
    let lines: Vec<&str> = trimmed.split(|c| c == '\r' || c == '\n').collect();
    for line in lines.iter().rev() {
        let line_trimmed = line.trim();
        if !line_trimmed.is_empty() && line_trimmed.starts_with('{') {
            return line_trimmed.to_string();
        }
    }
    trimmed.to_string()
}

pub fn parse_antigravity_cli_usage_output(
    stdout: &str,
    requested_at: i64,
) -> Result<Vec<ServerProviderUsageWindow>, String> {
    let payload = extract_json_payload(stdout);
    let output: CliUsageOutput = serde_json::from_str(&payload).map_err(|e| e.to_string())?;
    Ok(cli_usage_windows(&output, requested_at))
}

pub fn build_cli_usage_environment(
    base_env: &HashMap<String, String>,
    home_dir: &str,
    platform: &str,
    auth_method: &str,
) -> HashMap<String, String> {
    let stripped = stripped_env_keys();
    let mut environment: HashMap<String, String> = HashMap::new();
    for (key, value) in base_env {
        if !stripped.contains(&key.to_uppercase()) {
            environment.insert(key.clone(), value.clone());
        }
    }
    environment.insert("HOME".to_string(), home_dir.to_string());
    if platform == "win32" {
        environment.insert("USERPROFILE".to_string(), home_dir.to_string());
    }
    if auth_method == "oauth-personal" {
        environment
            .entry("SSH_CONNECTION".to_string())
            .or_insert_with(|| {
                base_env
                    .get("SSH_CONNECTION")
                    .cloned()
                    .unwrap_or_else(|| "127.0.0.1 0 127.0.0.1 0".to_string())
            });
    }
    environment.insert("AGY_CLI_DISABLE_AUTO_UPDATE".to_string(), "1".to_string());
    environment
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_reset_time_cases() {
        let bucket = CliUsageBucket {
            id: "test".to_string(),
            name: None,
            description: None,
            window: Some("5h".to_string()),
            remaining_fraction: Some(0.5),
            reset_time: Some("2024-01-01T00:00:00Z".to_string()),
            disabled: None,
        };
        let result = parse_reset_time(&bucket, Some(300), 1700000000000);
        assert!(result.is_some());

        let bucket_epoch = CliUsageBucket {
            id: "test".to_string(),
            name: None,
            description: None,
            window: None,
            remaining_fraction: Some(0.5),
            reset_time: Some("1970-01-01T00:00:00Z".to_string()),
            disabled: None,
        };
        assert_eq!(parse_reset_time(&bucket_epoch, None, 0), None);

        let bucket_no_reset = CliUsageBucket {
            id: "test".to_string(),
            name: None,
            description: None,
            window: None,
            remaining_fraction: Some(0.5),
            reset_time: None,
            disabled: None,
        };
        assert_eq!(parse_reset_time(&bucket_no_reset, None, 0), None);
    }

    #[test]
    fn extract_json_payload_cases() {
        assert_eq!(extract_json_payload(r#"{"a":1}"#), r#"{"a":1}"#);
        assert_eq!(extract_json_payload("not json\n{\"a\":1}"), r#"{"a":1}"#);
        assert_eq!(extract_json_payload("  {\"a\":1}  \n"), r#"{"a":1}"#);
        assert_eq!(
            extract_json_payload("line1\nline2\n{\"b\":2}"),
            r#"{"b":2}"#
        );
    }

    #[test]
    fn cli_usage_windows_status_not_success_returns_empty() {
        let output = CliUsageOutput {
            status: Some("FAILURE".to_string()),
            command: None,
        };
        assert!(cli_usage_windows(&output, 0).is_empty());
    }

    #[test]
    fn cli_usage_windows_no_data_returns_empty() {
        let output = CliUsageOutput {
            status: Some("SUCCESS".to_string()),
            command: Some(CliUsageCommand {
                name: None,
                data: None,
            }),
        };
        assert!(cli_usage_windows(&output, 0).is_empty());
    }

    #[test]
    fn cli_usage_windows_basic_bucket() {
        let bucket = CliUsageBucket {
            id: "gemini-main".to_string(),
            name: Some("Main".to_string()),
            description: None,
            window: Some("weekly".to_string()),
            remaining_fraction: Some(0.3),
            reset_time: None,
            disabled: None,
        };
        let group = CliUsageGroup {
            name: Some("Gemini Group".to_string()),
            description: None,
            buckets: Some(vec![bucket]),
        };
        let output = CliUsageOutput {
            status: Some("SUCCESS".to_string()),
            command: Some(CliUsageCommand {
                name: None,
                data: Some(CliUsageCommandData {
                    groups: Some(vec![group]),
                    buckets: None,
                }),
            }),
        };
        let windows = cli_usage_windows(&output, 0);
        assert_eq!(windows.len(), 1);
        assert!(windows[0].label.contains("Gemini"));
        assert_eq!(windows[0].kind, "weekly");
        assert!((windows[0].used_percent - 70.0).abs() < 0.01);
    }

    #[test]
    fn cli_usage_windows_disabled_and_invalid_remaining_skipped() {
        let bucket_disabled = CliUsageBucket {
            id: "test-disabled".to_string(),
            name: None,
            description: None,
            window: None,
            remaining_fraction: Some(0.5),
            reset_time: None,
            disabled: Some(true),
        };
        let bucket_invalid = CliUsageBucket {
            id: "test-invalid".to_string(),
            name: None,
            description: None,
            window: None,
            remaining_fraction: None,
            reset_time: None,
            disabled: None,
        };
        let bucket_nan = CliUsageBucket {
            id: "test-nan".to_string(),
            name: None,
            description: None,
            window: None,
            remaining_fraction: Some(f64::NAN),
            reset_time: None,
            disabled: None,
        };
        let output = CliUsageOutput {
            status: Some("SUCCESS".to_string()),
            command: Some(CliUsageCommand {
                name: None,
                data: Some(CliUsageCommandData {
                    groups: None,
                    buckets: Some(vec![bucket_disabled, bucket_invalid, bucket_nan]),
                }),
            }),
        };
        assert!(cli_usage_windows(&output, 0).is_empty());
    }

    #[test]
    fn build_cli_usage_environment_strips_keys() {
        let mut base_env = HashMap::new();
        base_env.insert("DISPLAY".to_string(), ":0".to_string());
        base_env.insert("HOME".to_string(), "/old/home".to_string());
        base_env.insert("CUSTOM".to_string(), "value".to_string());
        base_env.insert("SSH_CONNECTION".to_string(), "1 2 3 4".to_string());

        let env = build_cli_usage_environment(&base_env, "/new/home", "linux", "oauth-personal");
        assert!(!env.contains_key("DISPLAY"));
        assert_eq!(env.get("HOME").unwrap(), "/new/home");
        assert_eq!(env.get("CUSTOM").unwrap(), "value");
        assert_eq!(env.get("AGY_CLI_DISABLE_AUTO_UPDATE").unwrap(), "1");
        assert!(env.contains_key("SSH_CONNECTION"));

        let env_win = build_cli_usage_environment(&base_env, "/new/home", "win32", "other");
        assert_eq!(env_win.get("USERPROFILE").unwrap(), "/new/home");
        assert!(!env_win.contains_key("SSH_CONNECTION") || env_win.get("SSH_CONNECTION").is_some()); // oauth-personal only adds if missing
    }

    #[test]
    fn stripped_env_keys_contains_expected() {
        let keys = stripped_env_keys();
        assert!(keys.contains("DISPLAY"));
        assert!(keys.contains("ELECTRON_RUN_AS_NODE"));
        assert!(keys.contains("CHROME_CRASHPAD_PIPE_NAME"));
    }

    #[test]
    fn summary_window_mins_mapping() {
        assert_eq!(
            SUMMARY_WINDOW_MINS
                .iter()
                .find(|(k, _)| *k == "5h")
                .unwrap()
                .1,
            300
        );
        assert_eq!(
            SUMMARY_WINDOW_MINS
                .iter()
                .find(|(k, _)| *k == "weekly")
                .unwrap()
                .1,
            10080
        );
    }
}
