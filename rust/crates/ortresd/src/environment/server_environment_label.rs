#![allow(dead_code)]

//! Port of `apps/server/src/environment/ServerEnvironmentLabel.ts`.

use std::collections::HashMap;
use std::fmt;

use serde_json::Value;

use crate::process_runner::{ProcessRunInput, ProcessRunner};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveServerEnvironmentLabelInput {
    pub cwd_base_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerEnvironmentLabelCommandProbe {
    MacosComputerName,
    LinuxPrettyHostname,
}

impl ServerEnvironmentLabelCommandProbe {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MacosComputerName => "macos-computer-name",
            Self::LinuxPrettyHostname => "linux-pretty-hostname",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ServerEnvironmentLabelFileError {
    pub operation: String,
    pub path: String,
    pub cause: Value,
}

impl ServerEnvironmentLabelFileError {
    pub fn message(&self) -> String {
        format!(
            "Failed to {} environment-label file at {}.",
            self.operation, self.path
        )
    }
}

impl fmt::Display for ServerEnvironmentLabelFileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ServerEnvironmentLabelFileError {}

#[derive(Debug, Clone, PartialEq)]
pub struct ServerEnvironmentLabelCommandError {
    pub probe: ServerEnvironmentLabelCommandProbe,
    pub executable: String,
    pub argument_count: usize,
    pub cause: Value,
}

impl ServerEnvironmentLabelCommandError {
    pub fn message(&self) -> String {
        format!(
            "Failed to run environment-label probe '{}' with {}.",
            self.probe.as_str(),
            self.executable
        )
    }
}

impl fmt::Display for ServerEnvironmentLabelCommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ServerEnvironmentLabelCommandError {}

/// `normalizeLabel`.
pub fn normalize_label(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// `parseMachineInfoValue`.
pub fn parse_machine_info_value(raw: &str, key: &str) -> Option<String> {
    for line in raw.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some(rest) = trimmed.strip_prefix(&format!("{key}=")) else {
            continue;
        };
        let value = rest.trim();
        if (value.starts_with('"') && value.ends_with('"') && value.len() >= 2)
            || (value.starts_with('\'') && value.ends_with('\'') && value.len() >= 2)
        {
            return normalize_label(Some(&value[1..value.len() - 1]));
        }
        return normalize_label(Some(value));
    }
    None
}

const MACHINE_INFO_PATH: &str = "/etc/machine-info";

/// `readLinuxMachineInfo`. File access is injected so tests can feed the
/// document the way the TS FileSystem service does.
pub fn read_linux_machine_info(
    exists: &dyn Fn(&str) -> Result<bool, String>,
    read_file: &dyn Fn(&str) -> Result<String, String>,
) -> Option<String> {
    let inspected = exists(MACHINE_INFO_PATH).map_err(|cause| ServerEnvironmentLabelFileError {
        operation: "inspect".into(),
        path: MACHINE_INFO_PATH.into(),
        cause: Value::String(cause),
    });
    match inspected {
        Ok(false) => None,
        Err(_) => None,
        Ok(true) => read_file(MACHINE_INFO_PATH)
            .map_err(|cause| ServerEnvironmentLabelFileError {
                operation: "read".into(),
                path: MACHINE_INFO_PATH.into(),
                cause: Value::String(cause),
            })
            .ok(),
    }
}

/// `runFriendlyLabelCommand`.
pub async fn run_friendly_label_command(
    process_runner: &ProcessRunner,
    probe: ServerEnvironmentLabelCommandProbe,
    command: &str,
    args: &[String],
) -> Option<String> {
    let input = ProcessRunInput {
        command: command.to_owned(),
        args: args.to_vec(),
        cwd: None,
        spawn_cwd: None,
        // Server startup waits on this; hostnamectl can block on D-Bus when hostnamed is down.
        timeout: Some("5 seconds".to_owned()),
        env: None,
        stdin: None,
        on_stdout_chunk: None,
        on_spawn: None,
        max_output_bytes: None,
        output_mode: None,
        truncated_marker: None,
        timeout_behavior: Some("timedOutResult".to_owned()),
    };
    let result = process_runner.run(input).await;
    let result = match result {
        Ok(result) => result,
        Err(cause) => {
            let error = ServerEnvironmentLabelCommandError {
                probe,
                executable: command.to_owned(),
                argument_count: args.len(),
                cause: Value::String(cause.to_string()),
            };
            let _ = error.message();
            return None;
        }
    };
    if result.code != Some(0) {
        return None;
    }
    normalize_label(Some(&result.stdout))
}

/// `resolveFriendlyHostLabel`.
pub async fn resolve_friendly_host_label(
    process_runner: &ProcessRunner,
    platform: &str,
    exists: &dyn Fn(&str) -> Result<bool, String>,
    read_file: &dyn Fn(&str) -> Result<String, String>,
) -> Option<String> {
    if platform == "darwin" {
        return run_friendly_label_command(
            process_runner,
            ServerEnvironmentLabelCommandProbe::MacosComputerName,
            "scutil",
            &["--get".to_owned(), "ComputerName".to_owned()],
        )
        .await;
    }
    if platform == "linux" {
        let machine_info = normalize_label(read_linux_machine_info(exists, read_file).as_deref());
        if let Some(machine_info) = machine_info
            && let Some(pretty_hostname) =
                parse_machine_info_value(&machine_info, "PRETTY_HOSTNAME")
        {
            return Some(pretty_hostname);
        }
        return run_friendly_label_command(
            process_runner,
            ServerEnvironmentLabelCommandProbe::LinuxPrettyHostname,
            "hostnamectl",
            &["--pretty".to_owned()],
        )
        .await;
    }
    None
}

const KERNEL_RELEASE_PATH: &str = "/proc/sys/kernel/osrelease";

/// `isWsl`.
pub fn is_wsl(platform: &str, read_file: &dyn Fn(&str) -> Result<String, String>) -> bool {
    if platform != "linux" {
        return false;
    }
    let kernel_release = read_file(KERNEL_RELEASE_PATH).unwrap_or_default();
    kernel_release.to_lowercase().contains("microsoft")
}

/// `labelOverride`: `ORTRES_ENVIRONMENT_LABEL` from the provided environment.
pub fn label_override(environment: &HashMap<String, String>) -> Option<String> {
    normalize_label(
        environment
            .get("ORTRES_ENVIRONMENT_LABEL")
            .map(String::as_str),
    )
}

/// `resolveServerEnvironmentLabel`.
pub async fn resolve_server_environment_label(
    input: &ResolveServerEnvironmentLabelInput,
    platform: &str,
    hostname: &str,
    environment: &HashMap<String, String>,
    file_exists: &dyn Fn(&str) -> Result<bool, String>,
    read_file: &dyn Fn(&str) -> Result<String, String>,
    process_runner: &ProcessRunner,
) -> String {
    if let Some(override_label) = label_override(environment) {
        return override_label;
    }
    if let Some(friendly_host_label) =
        resolve_friendly_host_label(process_runner, platform, file_exists, read_file).await
    {
        return friendly_host_label;
    }
    if let Some(hostname) = normalize_label(Some(hostname)) {
        if is_wsl(platform, read_file) {
            let distro = normalize_label(environment.get("WSL_DISTRO_NAME").map(String::as_str));
            return match distro {
                Some(distro) => format!("{hostname} WSL ({distro})"),
                None => format!("{hostname} WSL"),
            };
        }
        return hostname;
    }
    normalize_label(Some(&input.cwd_base_name)).unwrap_or_else(|| "T3 environment".to_owned())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use futures::future::BoxFuture;
    use futures::stream::{self, StreamExt};

    use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner};

    struct PendingHandle;
    impl ChildProcessHandle for PendingHandle {
        fn stdout(&self) -> futures::stream::BoxStream<'static, Result<Vec<u8>, Value>> {
            stream::pending().boxed()
        }
        fn stderr(&self) -> futures::stream::BoxStream<'static, Result<Vec<u8>, Value>> {
            stream::pending().boxed()
        }
        fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
            Box::pin(async { Ok(()) })
        }
        fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
            Box::pin(std::future::pending())
        }
    }

    struct NeverExitsSpawner;
    impl ChildProcessSpawner for NeverExitsSpawner {
        fn spawn(
            &self,
            _command: String,
            _args: Vec<String>,
            _cwd: Option<String>,
            _env: Option<HashMap<String, String>>,
            _extend_env: bool,
            _shell: bool,
            _force_kill_after_ms: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
            Box::pin(async { Ok(Arc::new(PendingHandle) as Arc<dyn ChildProcessHandle>) })
        }
    }

    struct ExitHandle(i32);
    impl ChildProcessHandle for ExitHandle {
        fn stdout(&self) -> futures::stream::BoxStream<'static, Result<Vec<u8>, Value>> {
            stream::empty().boxed()
        }
        fn stderr(&self) -> futures::stream::BoxStream<'static, Result<Vec<u8>, Value>> {
            stream::empty().boxed()
        }
        fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
            Box::pin(async { Ok(()) })
        }
        fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
            let code = self.0;
            Box::pin(async move { Ok(code) })
        }
    }

    struct ExitsWithFailureSpawner;
    impl ChildProcessSpawner for ExitsWithFailureSpawner {
        fn spawn(
            &self,
            _command: String,
            _args: Vec<String>,
            _cwd: Option<String>,
            _env: Option<HashMap<String, String>>,
            _extend_env: bool,
            _shell: bool,
            _force_kill_after_ms: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
            Box::pin(async { Ok(Arc::new(ExitHandle(1)) as Arc<dyn ChildProcessHandle>) })
        }
    }

    fn no_files(_path: &str) -> Result<bool, String> {
        Ok(false)
    }

    fn empty_file(_path: &str) -> Result<String, String> {
        Ok(String::new())
    }

    #[tokio::test]
    async fn falls_back_to_the_hostname_when_hostnamectl_never_answers() {
        let runner =
            crate::process_runner::make(Arc::new(NeverExitsSpawner), "linux", HashMap::new(), None);
        let input = ResolveServerEnvironmentLabelInput {
            cwd_base_name: "project".into(),
        };
        let label = resolve_server_environment_label(
            &input,
            "linux",
            "devbox",
            &HashMap::new(),
            &no_files,
            &empty_file,
            &runner,
        )
        .await;
        assert_eq!(label, "devbox");
    }

    #[tokio::test]
    async fn qualifies_the_inherited_windows_hostname_only_inside_wsl() {
        let runner = crate::process_runner::make(
            Arc::new(ExitsWithFailureSpawner),
            "linux",
            HashMap::new(),
            None,
        );
        let mut environment = HashMap::new();
        environment.insert("WSL_DISTRO_NAME".to_owned(), "Ubuntu".to_owned());
        struct Case {
            kernel: &'static str,
            machine_info: Option<&'static str>,
            expected: &'static str,
        }
        let cases = [
            Case {
                kernel: "6.6.87.2-microsoft-standard-WSL2",
                machine_info: None,
                expected: "DESKTOP-PC WSL (Ubuntu)",
            },
            Case {
                kernel: "6.8.0-45-generic",
                machine_info: None,
                expected: "DESKTOP-PC",
            },
            Case {
                kernel: "6.6.87.2-microsoft-standard-WSL2",
                machine_info: Some("PRETTY_HOSTNAME=\"Work WSL\""),
                expected: "Work WSL",
            },
        ];
        for case in cases {
            let kernel = case.kernel;
            let machine_info = case.machine_info;
            let expected = case.expected;
            let exists =
                move |path: &str| Ok(path == "/etc/machine-info" && machine_info.is_some());
            let read = move |path: &str| match path {
                "/proc/sys/kernel/osrelease" => Ok(format!("{kernel}\n")),
                "/etc/machine-info" => Ok(machine_info.unwrap_or("").to_owned()),
                _ => Err("missing".to_owned()),
            };
            let input = ResolveServerEnvironmentLabelInput {
                cwd_base_name: "project".into(),
            };
            let label = resolve_server_environment_label(
                &input,
                "linux",
                "DESKTOP-PC",
                &environment,
                &exists,
                &read,
                &runner,
            )
            .await;
            assert_eq!(label, expected, "{}", kernel);
        }
    }

    #[test]
    fn normalizes_labels_and_parses_machine_info_values() {
        assert_eq!(
            normalize_label(Some("  Work WSL  ")),
            Some("Work WSL".into())
        );
        assert_eq!(normalize_label(Some("   ")), None);
        assert_eq!(normalize_label(None), None);
        assert_eq!(
            parse_machine_info_value("# c\nPRETTY_HOSTNAME=\"Work WSL\"\n", "PRETTY_HOSTNAME"),
            Some("Work WSL".into())
        );
        assert_eq!(
            parse_machine_info_value("PRETTY_HOSTNAME='Lab'\r\n", "PRETTY_HOSTNAME"),
            Some("Lab".into())
        );
        assert_eq!(
            parse_machine_info_value("PRETTY_HOSTNAME=Box\n", "PRETTY_HOSTNAME"),
            Some("Box".into())
        );
        assert_eq!(
            parse_machine_info_value("PRETTY_HOSTNAME=\n", "PRETTY_HOSTNAME"),
            None
        );
    }
}
