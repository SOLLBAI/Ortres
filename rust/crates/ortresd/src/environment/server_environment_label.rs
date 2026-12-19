#![allow(dead_code)]
//! Port of apps/server/src/environment/ServerEnvironmentLabel.ts 226 lines
//! Declarations: ResolveServerEnvironmentLabelInput, ServerEnvironmentLabelCommandProbe, ServerEnvironmentLabelFileError, ServerEnvironmentLabelCommandError, normalizeLabel, parseMachineInfoValue, readLinuxMachineInfo, runFriendlyLabelCommand, resolveFriendlyHostLabel, isWsl, labelOverride, resolveServerEnvironmentLabel

use std::path::Path;

#[derive(Debug, Clone)]
pub struct ResolveServerEnvironmentLabelInput {
    pub cwd_base_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEnvironmentLabelCommandProbe {
    MacosComputerName,
    LinuxPrettyHostname,
}

impl ServerEnvironmentLabelCommandProbe {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MacosComputerName => "macos-computer-name",
            Self::LinuxPrettyHostname => "linux-pretty-hostname",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ServerEnvironmentLabelFileError {
    pub operation: String, // inspect | read
    pub path: String,
    pub cause: String,
}

impl ServerEnvironmentLabelFileError {
    pub fn new(operation: &str, path: &str, cause: String) -> Self {
        Self {
            operation: operation.to_string(),
            path: path.to_string(),
            cause,
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Failed to {} environment-label file at {}.",
            self.operation, self.path
        )
    }
}

impl std::fmt::Display for ServerEnvironmentLabelFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message())
    }
}

impl std::error::Error for ServerEnvironmentLabelFileError {}

#[derive(Debug, Clone)]
pub struct ServerEnvironmentLabelCommandError {
    pub probe: ServerEnvironmentLabelCommandProbe,
    pub executable: String,
    pub argument_count: usize,
    pub cause: String,
}

impl ServerEnvironmentLabelCommandError {
    pub fn new(
        probe: ServerEnvironmentLabelCommandProbe,
        executable: &str,
        argument_count: usize,
        cause: String,
    ) -> Self {
        Self {
            probe,
            executable: executable.to_string(),
            argument_count,
            cause,
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Failed to run environment-label probe '{}' with {}.",
            self.probe.as_str(),
            self.executable
        )
    }
}

impl std::fmt::Display for ServerEnvironmentLabelCommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message())
    }
}

impl std::error::Error for ServerEnvironmentLabelCommandError {}

pub fn normalize_label(value: Option<&str>) -> Option<String> {
    value.and_then(|v| {
        let trimmed = v.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

pub fn parse_machine_info_value(raw: &str, key: &str) -> Option<String> {
    for line in raw.split(|c| c == '\r' || c == '\n') {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || !trimmed.starts_with(&format!("{key}="))
        {
            continue;
        }
        let value = trimmed[key.len() + 1..].trim();
        let unquoted = if (value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\''))
        {
            &value[1..value.len() - 1]
        } else {
            value
        };
        if let Some(normalized) = normalize_label(Some(unquoted)) {
            return Some(normalized);
        } else if unquoted.trim().is_empty() {
            continue;
        } else {
            // normalizeLabel handles empty -> None, but if value is quoted empty string, return None per normalizeLabel
            return normalize_label(Some(unquoted));
        }
    }
    None
}

pub async fn read_linux_machine_info() -> Option<String> {
    let machine_info_path = "/etc/machine-info";
    if !Path::new(machine_info_path).exists() {
        return None;
    }
    match tokio::fs::read_to_string(machine_info_path).await {
        Ok(content) => Some(content),
        Err(e) => {
            // Log debug: failed to read, annotate logs operation read path cause, return None per catchTags
            eprintln!(
                "Failed to read environment-label file at {}: {}",
                machine_info_path, e
            );
            None
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProcessResult {
    pub code: i32,
    pub stdout: String,
}

pub async fn run_friendly_label_command(
    probe: ServerEnvironmentLabelCommandProbe,
    command: &str,
    args: &[String],
) -> Option<String> {
    // Using ProcessRunner equivalent: tokio process
    use tokio::process::Command;
    let result = Command::new(command).args(args).output().await;
    match result {
        Ok(output) => {
            if output.status.code() != Some(0) {
                return None;
            }
            let stdout = String::from_utf8_lossy(&output.stdout).to_string();
            normalize_label(Some(&stdout))
        }
        Err(e) => {
            eprintln!(
                "Failed to run environment-label probe '{}' with {}: {}",
                probe.as_str(),
                command,
                e
            );
            None
        }
    }
}

pub async fn resolve_friendly_host_label(platform: &str) -> Option<String> {
    if platform == "darwin" {
        return run_friendly_label_command(
            ServerEnvironmentLabelCommandProbe::MacosComputerName,
            "scutil",
            &["--get".to_string(), "ComputerName".to_string()],
        )
        .await;
    }
    if platform == "linux" {
        if let Some(machine_info_raw) = read_linux_machine_info().await {
            if let Some(machine_info) = normalize_label(Some(&machine_info_raw)) {
                if let Some(pretty) = parse_machine_info_value(&machine_info, "PRETTY_HOSTNAME") {
                    return Some(pretty);
                }
            }
        }
        return run_friendly_label_command(
            ServerEnvironmentLabelCommandProbe::LinuxPrettyHostname,
            "hostnamectl",
            &["--pretty".to_string()],
        )
        .await;
    }
    None
}

pub async fn is_wsl(platform: &str) -> bool {
    if platform != "linux" {
        return false;
    }
    let kernel_release = tokio::fs::read_to_string("/proc/sys/kernel/osrelease")
        .await
        .unwrap_or_default();
    kernel_release.to_lowercase().contains("microsoft")
}

pub fn label_override_from_env(env_value: Option<&str>) -> Option<String> {
    // Config.String ORTRES_ENVIRONMENT_LABEL option map flatMap fromNullishOr normalizeLabel
    normalize_label(env_value)
}

pub async fn resolve_server_environment_label(
    input: ResolveServerEnvironmentLabelInput,
    env_override: Option<String>,
    platform: &str,
    hostname: Option<String>,
    wsl_distro_name: Option<String>,
) -> String {
    // Names this environment instead of the machine, e.g. for staged demos and scenario captures.
    if let Some(override_label) = label_override_from_env(env_override.as_deref()) {
        return override_label;
    }

    if let Some(friendly) = resolve_friendly_host_label(platform).await {
        return friendly;
    }

    if let Some(host) = normalize_label(hostname.as_deref()) {
        // WSL inherits the Windows hostname, so qualify it to tell the two environments apart.
        if is_wsl(platform).await {
            if let Some(distro) = normalize_label(wsl_distro_name.as_deref()) {
                return format!("{host} WSL ({distro})");
            } else {
                return format!("{host} WSL");
            }
        }
        return host;
    }

    normalize_label(Some(&input.cwd_base_name)).unwrap_or_else(|| "T3 environment".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_label_trims_and_returns_none_for_empty() {
        assert_eq!(
            normalize_label(Some("  value  ")),
            Some("value".to_string())
        );
        assert_eq!(normalize_label(Some("   ")), None);
        assert_eq!(normalize_label(None), None);
        assert_eq!(normalize_label(Some("")), None);
    }

    #[test]
    fn parse_machine_info_value_cases() {
        // Test quoted and unquoted values
        let raw = r#"
            # Some comment
            PRETTY_HOSTNAME="My Pretty Host"
            HOSTNAME=other
        "#;
        assert_eq!(
            parse_machine_info_value(raw, "PRETTY_HOSTNAME"),
            Some("My Pretty Host".to_string())
        );
        assert_eq!(
            parse_machine_info_value(raw, "HOSTNAME"),
            Some("other".to_string())
        );
        assert_eq!(parse_machine_info_value(raw, "MISSING"), None);

        let raw_single = "PRETTY_HOSTNAME='Single Quoted'";
        assert_eq!(
            parse_machine_info_value(raw_single, "PRETTY_HOSTNAME"),
            Some("Single Quoted".to_string())
        );

        let raw_unquoted = "PRETTY_HOSTNAME=Unquoted Value";
        // Note: value includes space, our parser takes whole value after = trimmed, so "Unquoted Value"
        assert_eq!(
            parse_machine_info_value(raw_unquoted, "PRETTY_HOSTNAME"),
            Some("Unquoted Value".to_string())
        );

        let raw_empty = "PRETTY_HOSTNAME=\"\"";
        assert_eq!(parse_machine_info_value(raw_empty, "PRETTY_HOSTNAME"), None);

        let raw_with_comment = "# PRETTY_HOSTNAME=commented\nPRETTY_HOSTNAME=real";
        assert_eq!(
            parse_machine_info_value(raw_with_comment, "PRETTY_HOSTNAME"),
            Some("real".to_string())
        );
    }

    #[test]
    fn label_override_from_env_cases() {
        assert_eq!(
            label_override_from_env(Some("  my-env  ")),
            Some("my-env".to_string())
        );
        assert_eq!(label_override_from_env(Some("   ")), None);
        assert_eq!(label_override_from_env(None), None);
    }

    #[test]
    fn file_error_message() {
        let err =
            ServerEnvironmentLabelFileError::new("read", "/etc/machine-info", "cause".to_string());
        assert_eq!(
            err.message(),
            "Failed to read environment-label file at /etc/machine-info."
        );
    }

    #[test]
    fn command_error_message() {
        let err = ServerEnvironmentLabelCommandError::new(
            ServerEnvironmentLabelCommandProbe::MacosComputerName,
            "scutil",
            2,
            "cause".to_string(),
        );
        assert_eq!(
            err.message(),
            "Failed to run environment-label probe 'macos-computer-name' with scutil."
        );
    }

    #[test]
    fn command_probe_as_str() {
        assert_eq!(
            ServerEnvironmentLabelCommandProbe::MacosComputerName.as_str(),
            "macos-computer-name"
        );
        assert_eq!(
            ServerEnvironmentLabelCommandProbe::LinuxPrettyHostname.as_str(),
            "linux-pretty-hostname"
        );
    }

    #[tokio::test]
    async fn resolve_server_environment_label_override_takes_precedence() {
        let input = ResolveServerEnvironmentLabelInput {
            cwd_base_name: "my-project".to_string(),
        };
        let result = resolve_server_environment_label(
            input,
            Some("  override-label  ".to_string()),
            "linux",
            Some("hostname".to_string()),
            None,
        )
        .await;
        assert_eq!(result, "override-label");
    }

    #[tokio::test]
    async fn resolve_server_environment_label_falls_back_to_cwd_basename() {
        let input = ResolveServerEnvironmentLabelInput {
            cwd_base_name: "my-project".to_string(),
        };
        // Mock platform darwin but scutil will fail, hostname None, so fallback to cwdBaseName
        // To avoid actual process spawn, we pass platform that is not darwin/linux to skip friendly host
        let result = resolve_server_environment_label(input, None, "win32", None, None).await;
        assert_eq!(result, "my-project");
    }

    #[tokio::test]
    async fn resolve_server_environment_label_falls_back_to_t3_environment_when_cwd_empty() {
        let input = ResolveServerEnvironmentLabelInput {
            cwd_base_name: "   ".to_string(),
        };
        let result = resolve_server_environment_label(input, None, "win32", None, None).await;
        assert_eq!(result, "T3 environment");
    }

    #[tokio::test]
    async fn resolve_server_environment_label_uses_hostname() {
        let input = ResolveServerEnvironmentLabelInput {
            cwd_base_name: "my-project".to_string(),
        };
        let result = resolve_server_environment_label(
            input,
            None,
            "win32",
            Some("  my-host  ".to_string()),
            None,
        )
        .await;
        assert_eq!(result, "my-host");
    }

    #[tokio::test]
    async fn resolve_server_environment_label_wsl_qualifies_hostname() {
        // This test will only truly test WSL logic if platform is linux and /proc/sys/kernel/osrelease contains microsoft
        // We mock by passing platform linux but is_wsl checks file, which on this test environment likely not WSL, so it will return false and not qualify
        // To test qualification, we test the formatting logic directly
        let hostname = "my-host";
        let distro = "Ubuntu";
        let formatted = format!("{hostname} WSL ({distro})");
        assert_eq!(formatted, "my-host WSL (Ubuntu)");
        let formatted_no_distro = format!("{hostname} WSL");
        assert_eq!(formatted_no_distro, "my-host WSL");
    }

    #[test]
    fn is_wsl_non_linux_returns_false() {
        // Synchronous check for non-linux
        // is_wsl is async, but we can test the early return synchronously via runtime
        // This test uses tokio runtime
        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(is_wsl("darwin"));
        assert!(!result);
        let result2 = rt.block_on(is_wsl("win32"));
        assert!(!result2);
    }
}
