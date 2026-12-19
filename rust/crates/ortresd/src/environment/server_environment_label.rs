#![allow(dead_code)]

//! Port of `apps/server/src/environment/ServerEnvironmentLabel.ts`.

use std::fmt;

use ortres_shared::js_text::js_trim;

use crate::process_runner::{ProcessRunInput, ProcessRunner};

pub const SERVER_ENVIRONMENT_LABEL_COMMAND_PROBE: [&str; 2] =
    ["macos-computer-name", "linux-pretty-hostname"];

/// `ServerEnvironmentLabelCommandProbe`: one of `SERVER_ENVIRONMENT_LABEL_COMMAND_PROBE`.
pub type ServerEnvironmentLabelCommandProbe = &'static str;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveServerEnvironmentLabelInput {
    pub cwd_base_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerEnvironmentLabelFileError {
    pub operation: String,
    pub path: String,
    pub cause: String,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerEnvironmentLabelCommandError {
    pub probe: String,
    pub executable: String,
    pub argument_count: usize,
    pub cause: String,
}

impl ServerEnvironmentLabelCommandError {
    pub fn message(&self) -> String {
        format!(
            "Failed to run environment-label probe '{}' with {}.",
            self.probe, self.executable
        )
    }
}

impl fmt::Display for ServerEnvironmentLabelCommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ServerEnvironmentLabelCommandError {}

fn normalize_label(value: Option<&str>) -> Option<String> {
    let trimmed = js_trim(value?);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn parse_machine_info_value(raw: &str, key: &str) -> Option<String> {
    for line in raw.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let trimmed = js_trim(line);
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || !trimmed.starts_with(&format!("{key}="))
        {
            continue;
        }
        let value = js_trim(&trimmed[key.len() + 1..]);
        let quoted = (value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\''));
        if quoted {
            let inner = if value.len() >= 2 {
                &value[1..value.len() - 1]
            } else {
                ""
            };
            return normalize_label(Some(inner));
        }
        return normalize_label(Some(value));
    }
    None
}

fn read_linux_machine_info<Exists, Read>(exists: &Exists, read_file: &Read) -> Option<String>
where
    Exists: Fn(&str) -> Result<bool, String>,
    Read: Fn(&str) -> Result<String, String>,
{
    const MACHINE_INFO_PATH: &str = "/etc/machine-info";
    let exists_result = exists(MACHINE_INFO_PATH).map_err(|cause| {
        let _ = ServerEnvironmentLabelFileError {
            operation: "inspect".to_owned(),
            path: MACHINE_INFO_PATH.to_owned(),
            cause,
        }
        .message();
    });
    match exists_result {
        Err(()) => None,
        Ok(false) => None,
        Ok(true) => match read_file(MACHINE_INFO_PATH) {
            Ok(contents) => Some(contents),
            Err(cause) => {
                let _ = ServerEnvironmentLabelFileError {
                    operation: "read".to_owned(),
                    path: MACHINE_INFO_PATH.to_owned(),
                    cause,
                }
                .message();
                None
            }
        },
    }
}

async fn run_friendly_label_command(
    runner: &ProcessRunner,
    probe: ServerEnvironmentLabelCommandProbe,
    command: &str,
    args: &[&str],
) -> Option<String> {
    let input = ProcessRunInput {
        command: command.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        cwd: None,
        spawn_cwd: None,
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
    let result = match runner.run(input).await {
        Ok(result) => result,
        Err(cause) => {
            let _ = ServerEnvironmentLabelCommandError {
                probe: probe.to_owned(),
                executable: command.to_owned(),
                argument_count: args.len(),
                cause: cause.to_string(),
            }
            .message();
            return None;
        }
    };
    if result.code != Some(0) {
        return None;
    }
    normalize_label(Some(&result.stdout))
}

async fn resolve_friendly_host_label<Exists, Read>(
    platform: &str,
    exists: &Exists,
    read_file: &Read,
    runner: &ProcessRunner,
) -> Option<String>
where
    Exists: Fn(&str) -> Result<bool, String>,
    Read: Fn(&str) -> Result<String, String>,
{
    if platform == "darwin" {
        return run_friendly_label_command(
            runner,
            "macos-computer-name",
            "scutil",
            &["--get", "ComputerName"],
        )
        .await;
    }
    if platform == "linux" {
        let machine_info = normalize_label(read_linux_machine_info(exists, read_file).as_deref());
        if let Some(machine_info) = machine_info
            && let Some(pretty_hostname) =
                parse_machine_info_value(&machine_info, "PRETTY_HOSTNAME")
            && !pretty_hostname.is_empty()
        {
            return Some(pretty_hostname);
        }
        return run_friendly_label_command(
            runner,
            "linux-pretty-hostname",
            "hostnamectl",
            &["--pretty"],
        )
        .await;
    }
    None
}

fn is_wsl<Read>(platform: &str, read_file: &Read) -> bool
where
    Read: Fn(&str) -> Result<String, String>,
{
    if platform != "linux" {
        return false;
    }
    let kernel_release = read_file("/proc/sys/kernel/osrelease").unwrap_or_default();
    kernel_release.to_lowercase().contains("microsoft")
}

#[allow(clippy::too_many_arguments)]
pub async fn resolve_server_environment_label<Exists, Read>(
    input: &ResolveServerEnvironmentLabelInput,
    platform: &str,
    hostname: &str,
    environment: &[(String, Option<String>)],
    label_override: Option<&str>,
    exists: Exists,
    read_file: Read,
    runner: &ProcessRunner,
) -> String
where
    Exists: Fn(&str) -> Result<bool, String>,
    Read: Fn(&str) -> Result<String, String>,
{
    if let Some(override_value) = normalize_label(label_override) {
        return override_value;
    }

    if let Some(friendly_host_label) =
        resolve_friendly_host_label(platform, &exists, &read_file, runner).await
    {
        return friendly_host_label;
    }

    if let Some(hostname) = normalize_label(Some(hostname)) {
        if is_wsl(platform, &read_file) {
            let distro = environment
                .iter()
                .find(|(key, _)| key == "WSL_DISTRO_NAME")
                .and_then(|(_, value)| normalize_label(value.as_deref()));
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
    use std::collections::HashMap;
    use std::sync::Arc;

    use futures::future::BoxFuture;
    use futures::stream::{self, BoxStream, StreamExt};

    use super::*;
    use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner, make};

    struct PendingHandle;

    impl ChildProcessHandle for PendingHandle {
        fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, serde_json::Value>> {
            stream::pending().boxed()
        }

        fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, serde_json::Value>> {
            stream::pending().boxed()
        }

        fn write_stdin(
            &self,
            _input: Vec<u8>,
        ) -> BoxFuture<'static, Result<(), serde_json::Value>> {
            Box::pin(async { Ok(()) })
        }

        fn exit_code(&self) -> BoxFuture<'static, Result<i32, serde_json::Value>> {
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
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, serde_json::Value>> {
            Box::pin(async { Ok(Arc::new(PendingHandle) as Arc<dyn ChildProcessHandle>) })
        }
    }

    struct ExitHandle(i32);

    impl ChildProcessHandle for ExitHandle {
        fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, serde_json::Value>> {
            stream::empty().boxed()
        }

        fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, serde_json::Value>> {
            stream::empty().boxed()
        }

        fn write_stdin(
            &self,
            _input: Vec<u8>,
        ) -> BoxFuture<'static, Result<(), serde_json::Value>> {
            Box::pin(async { Ok(()) })
        }

        fn exit_code(&self) -> BoxFuture<'static, Result<i32, serde_json::Value>> {
            let code = self.0;
            Box::pin(async move { Ok(code) })
        }
    }

    struct ExitSpawner(i32);

    impl ChildProcessSpawner for ExitSpawner {
        fn spawn(
            &self,
            _command: String,
            _args: Vec<String>,
            _cwd: Option<String>,
            _env: Option<HashMap<String, String>>,
            _extend_env: bool,
            _shell: bool,
            _force_kill_after_ms: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, serde_json::Value>> {
            let code = self.0;
            Box::pin(async move { Ok(Arc::new(ExitHandle(code)) as Arc<dyn ChildProcessHandle>) })
        }
    }

    #[tokio::test]
    async fn falls_back_to_the_hostname_when_hostnamectl_never_answers() {
        let runner = make(Arc::new(NeverExitsSpawner), "linux", HashMap::new(), None);
        let label = resolve_server_environment_label(
            &ResolveServerEnvironmentLabelInput {
                cwd_base_name: "project".to_owned(),
            },
            "linux",
            "devbox",
            &[],
            None,
            |_path| Ok(false),
            |_path| Ok(String::new()),
            &runner,
        )
        .await;
        assert_eq!(label, "devbox");
    }

    #[tokio::test]
    async fn qualifies_the_inherited_windows_hostname_only_inside_wsl() {
        let cases = [
            (
                "6.6.87.2-microsoft-standard-WSL2",
                None,
                "DESKTOP-PC WSL (Ubuntu)",
            ),
            ("6.8.0-45-generic", None, "DESKTOP-PC"),
            (
                "6.6.87.2-microsoft-standard-WSL2",
                Some("PRETTY_HOSTNAME=\"Work WSL\""),
                "Work WSL",
            ),
        ];
        for (kernel, machine_info, expected) in cases {
            let files: HashMap<&str, Option<String>> = HashMap::from([
                ("/proc/sys/kernel/osrelease", Some(format!("{kernel}\n"))),
                ("/etc/machine-info", machine_info.map(str::to_owned)),
            ]);
            let runner = make(Arc::new(ExitSpawner(1)), "linux", HashMap::new(), None);
            let exists_files = files.clone();
            let read_files = files;
            let label = resolve_server_environment_label(
                &ResolveServerEnvironmentLabelInput {
                    cwd_base_name: "project".to_owned(),
                },
                "linux",
                "DESKTOP-PC",
                &[("WSL_DISTRO_NAME".to_owned(), Some("Ubuntu".to_owned()))],
                None,
                move |path| Ok(exists_files.get(path).is_some_and(Option::is_some)),
                move |path| {
                    Ok(read_files
                        .get(path)
                        .and_then(Clone::clone)
                        .unwrap_or_default())
                },
                &runner,
            )
            .await;
            assert_eq!(label, expected, "{kernel}");
        }
    }
}
