#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/device/DeviceToolchain.ts`.
//!
//! The Effect `FileSystem`/`Path`/`ProcessRunner` services are passed explicitly: filesystem paths
//! use `std::path`, and process execution takes a [`ProcessRunner`].

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::process_runner::{ProcessRunError, ProcessRunInput, ProcessRunOutput, ProcessRunner};

const DEVICE_HUB_PACKAGE: &str = "expo-device-hub";
pub const DEVICE_HUB_VERSION: &str = "0.26.1";
const AGENT_DEVICE_PACKAGE: &str = "agent-device";
pub const AGENT_DEVICE_VERSION: &str = "0.21.41";

const INSTALL_TIMEOUT: &str = "10 minutes";
static INSTALL_LOCK: Mutex<()> = Mutex::const_new(());

static VERSION_PATTERN: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[a-zA-Z0-9.-]+)?$").ok());

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceToolPaths {
    pub install_dir: String,
    pub entry_path: String,
    pub sentinel_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceToolchainPaths {
    pub hub: DeviceToolPaths,
    pub agent_device: DeviceToolPaths,
}

/// `DeviceToolchainInstallError` (`Schema.TaggedError`).
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceToolchainInstallError {
    pub tool: String,
    pub step: String,
    pub exit_code: Option<i32>,
    pub reason: Option<String>,
    pub cause: Option<Value>,
}

impl DeviceToolchainInstallError {
    pub fn message(&self) -> String {
        if self.reason.as_deref() == Some("npm_not_found") {
            return "Device support needs npm, which is not on the Ortres server's PATH. Install npm (it comes with Node.js from nodejs.org), restart Ortres, then retry.".to_string();
        }
        let suffix = match self.exit_code {
            Some(exit_code) => format!(" (exit code {exit_code})"),
            None => String::new(),
        };
        format!(
            "Installing {} failed while {}{suffix}.",
            self.tool, self.step
        )
    }
}

impl std::fmt::Display for DeviceToolchainInstallError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for DeviceToolchainInstallError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolSpec {
    pub name: String,
    pub version: String,
    pub entry: Vec<String>,
}

static HUB_SPEC: LazyLock<ToolSpec> = LazyLock::new(|| ToolSpec {
    name: DEVICE_HUB_PACKAGE.to_string(),
    version: DEVICE_HUB_VERSION.to_string(),
    entry: vec![
        "dist".to_string(),
        "server".to_string(),
        "cli.mjs".to_string(),
    ],
});

static AGENT_DEVICE_SPEC: LazyLock<ToolSpec> = LazyLock::new(|| ToolSpec {
    name: AGENT_DEVICE_PACKAGE.to_string(),
    version: AGENT_DEVICE_VERSION.to_string(),
    entry: vec!["bin".to_string(), "agent-device.mjs".to_string()],
});

fn path_string(path: PathBuf) -> String {
    path.to_string_lossy().into_owned()
}

fn tool_paths(base_dir: &str, spec: &ToolSpec) -> DeviceToolPaths {
    let install_dir = Path::new(base_dir)
        .join("tools")
        .join(&spec.name)
        .join(&spec.version);
    let mut entry = install_dir.join("node_modules").join(&spec.name);
    for segment in &spec.entry {
        entry = entry.join(segment);
    }
    let sentinel = install_dir.join(".install-complete");
    DeviceToolPaths {
        install_dir: path_string(install_dir),
        entry_path: path_string(entry),
        sentinel_path: path_string(sentinel),
    }
}

fn device_toolchain_paths(base_dir: &str) -> DeviceToolchainPaths {
    DeviceToolchainPaths {
        hub: tool_paths(base_dir, &HUB_SPEC),
        agent_device: tool_paths(base_dir, &AGENT_DEVICE_SPEC),
    }
}

pub fn agent_device_state_dir(state_dir: &str) -> String {
    path_string(Path::new(state_dir).join("device").join("agent-device"))
}

fn is_installed(paths: &DeviceToolPaths, version: &str) -> bool {
    let entry_exists = Path::new(&paths.entry_path).exists();
    let sentinel = std::fs::read_to_string(&paths.sentinel_path).ok();
    entry_exists
        && sentinel
            .as_deref()
            .is_some_and(|value| value.trim() == version)
}

fn is_command_not_found(error: &ProcessRunError) -> bool {
    match error {
        ProcessRunError::ProcessSpawnError(error) => {
            error
                .cause
                .get("reason")
                .and_then(|reason| reason.get("_tag"))
                .and_then(Value::as_str)
                == Some("NotFound")
                || error.cause.get("reason").and_then(Value::as_str) == Some("NotFound")
                || error.cause.get("_tag").and_then(Value::as_str) == Some("NotFound")
        }
        _ => false,
    }
}

fn cause_value(error: &std::io::Error) -> Value {
    json!({ "message": error.to_string() })
}

pub(crate) fn output_value(output: &ProcessRunOutput) -> Value {
    json!({
        "code": output.code,
        "stdout": output.stdout,
        "stderr": output.stderr,
        "timedOut": output.timed_out,
        "stdoutTruncated": output.stdout_truncated,
        "stderrTruncated": output.stderr_truncated,
        "stdoutInvalidUtf8": output.stdout_invalid_utf8,
        "stderrInvalidUtf8": output.stderr_invalid_utf8,
    })
}

pub(crate) fn run_error_value(error: &ProcessRunError) -> Value {
    let tag = match error {
        ProcessRunError::ProcessSpawnError(_) => "ProcessSpawnError",
        ProcessRunError::ProcessStdinError(_) => "ProcessStdinError",
        ProcessRunError::ProcessOutputLimitError(_) => "ProcessOutputLimitError",
        ProcessRunError::ProcessReadError(_) => "ProcessReadError",
        ProcessRunError::ProcessTimeoutError(_) => "ProcessTimeoutError",
    };
    json!({ "_tag": tag, "message": error.to_string() })
}

fn install_error(
    spec: &ToolSpec,
    step: &str,
    exit_code: Option<i32>,
    reason: Option<&str>,
    cause: Option<Value>,
) -> DeviceToolchainInstallError {
    DeviceToolchainInstallError {
        tool: spec.name.clone(),
        step: step.to_string(),
        exit_code,
        reason: reason.map(str::to_string),
        cause,
    }
}

fn run_error_to_install_error(
    spec: &ToolSpec,
    error: &ProcessRunError,
) -> DeviceToolchainInstallError {
    let reason = if is_command_not_found(error) {
        Some("npm_not_found")
    } else {
        None
    };
    install_error(
        spec,
        "running npm install",
        None,
        reason,
        Some(run_error_value(error)),
    )
}

fn process_input(command: &str, args: Vec<String>, timeout: &str) -> ProcessRunInput {
    ProcessRunInput {
        command: command.to_string(),
        args,
        cwd: None,
        spawn_cwd: None,
        timeout: Some(timeout.to_string()),
        env: None,
        stdin: None,
        on_stdout_chunk: None,
        on_spawn: None,
        max_output_bytes: None,
        output_mode: None,
        truncated_marker: None,
        timeout_behavior: None,
    }
}

async fn install_tool(
    runner: &ProcessRunner,
    spec: &ToolSpec,
    paths: &DeviceToolPaths,
) -> Result<DeviceToolPaths, DeviceToolchainInstallError> {
    if is_installed(paths, &spec.version) {
        return Ok(paths.clone());
    }

    let install_dir = PathBuf::from(&paths.install_dir);
    let parent_dir = install_dir
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    if install_dir.exists() {
        std::fs::remove_dir_all(&install_dir).map_err(|error| {
            install_error(
                spec,
                "removing an incomplete install",
                None,
                None,
                Some(cause_value(&error)),
            )
        })?;
    }
    std::fs::create_dir_all(&parent_dir).map_err(|error| {
        install_error(
            spec,
            "preparing the install directory",
            None,
            None,
            Some(cause_value(&error)),
        )
    })?;
    let staging = tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(&parent_dir)
        .map_err(|error| {
            install_error(
                spec,
                "preparing the install directory",
                None,
                None,
                Some(cause_value(&error)),
            )
        })?;
    let staging_dir = staging.keep();
    let staging_dir_text = path_string(staging_dir.clone());

    let result = async {
        let install_args = vec![
            "install".to_string(),
            "--prefix".to_string(),
            staging_dir_text.clone(),
            "--no-fund".to_string(),
            "--no-audit".to_string(),
            format!("{}@{}", spec.name, spec.version),
        ];
        let npm_result = match runner
            .run(process_input("npm", install_args.clone(), INSTALL_TIMEOUT))
            .await
        {
            Ok(output) => output,
            Err(error) if is_command_not_found(&error) => {
                let mut pnpm_args = vec![
                    "--package=npm@11".to_string(),
                    "dlx".to_string(),
                    "npm".to_string(),
                ];
                pnpm_args.extend(install_args);
                match runner
                    .run(process_input("pnpm", pnpm_args, INSTALL_TIMEOUT))
                    .await
                {
                    Ok(output) => output,
                    Err(error) => return Err(run_error_to_install_error(spec, &error)),
                }
            }
            Err(error) => return Err(run_error_to_install_error(spec, &error)),
        };

        if npm_result.code != Some(0) {
            return Err(install_error(
                spec,
                "running npm install",
                npm_result.code,
                None,
                Some(output_value(&npm_result)),
            ));
        }

        let mut staged_entry = staging_dir.join("node_modules").join(&spec.name);
        for segment in &spec.entry {
            staged_entry = staged_entry.join(segment);
        }
        if !staged_entry.exists() {
            return Err(install_error(
                spec,
                "verifying the installed entry point",
                None,
                None,
                None,
            ));
        }

        let sentinel = staging_dir.join(".install-complete");
        std::fs::write(&sentinel, format!("{}\n", spec.version)).map_err(|error| {
            install_error(
                spec,
                "recording the completed install",
                None,
                None,
                Some(cause_value(&error)),
            )
        })?;

        if let Err(error) = std::fs::rename(&staging_dir, &install_dir)
            && !is_installed(paths, &spec.version)
        {
            return Err(install_error(
                spec,
                "publishing the install",
                None,
                None,
                Some(cause_value(&error)),
            ));
        }
        Ok(paths.clone())
    }
    .await;

    let _ = std::fs::remove_dir_all(&staging_dir);
    result
}

async fn ensure_tool(
    base_dir: &str,
    spec: &ToolSpec,
    select: fn(&DeviceToolchainPaths) -> &DeviceToolPaths,
    runner: &ProcessRunner,
) -> Result<DeviceToolPaths, DeviceToolchainInstallError> {
    let paths = device_toolchain_paths(base_dir);
    let selected = select(&paths).clone();
    let _guard = INSTALL_LOCK.lock().await;
    install_tool(runner, spec, &selected).await
}

pub async fn ensure_device_hub(
    base_dir: &str,
    runner: &ProcessRunner,
) -> Result<DeviceToolPaths, DeviceToolchainInstallError> {
    ensure_tool(base_dir, &HUB_SPEC, |paths| &paths.hub, runner).await
}

pub async fn ensure_agent_device(
    base_dir: &str,
    runner: &ProcessRunner,
) -> Result<DeviceToolPaths, DeviceToolchainInstallError> {
    ensure_tool(
        base_dir,
        &AGENT_DEVICE_SPEC,
        |paths| &paths.agent_device,
        runner,
    )
    .await
}

fn is_tool_installed(
    base_dir: &str,
    spec: &ToolSpec,
    select: fn(&DeviceToolchainPaths) -> &DeviceToolPaths,
) -> bool {
    let paths = device_toolchain_paths(base_dir);
    is_installed(select(&paths), &spec.version)
}

pub fn is_device_hub_installed(base_dir: &str) -> bool {
    is_tool_installed(base_dir, &HUB_SPEC, |paths| &paths.hub)
}

pub fn is_agent_device_installed(base_dir: &str) -> bool {
    is_tool_installed(base_dir, &AGENT_DEVICE_SPEC, |paths| &paths.agent_device)
}

pub fn installed_agent_device_entry(base_dir: &str, versions: &[String]) -> Option<String> {
    for version in versions {
        let spec = ToolSpec {
            name: AGENT_DEVICE_PACKAGE.to_string(),
            version: version.clone(),
            entry: AGENT_DEVICE_SPEC.entry.clone(),
        };
        let paths = tool_paths(base_dir, &spec);
        if is_installed(&paths, version) {
            return Some(paths.entry_path);
        }
    }
    None
}

struct ReadFs {
    read_dir: fn(&str) -> std::io::Result<Vec<String>>,
    read_to_string: fn(&str) -> std::io::Result<String>,
    exists: fn(&str) -> bool,
}

fn default_read_fs() -> ReadFs {
    ReadFs {
        read_dir: |directory| {
            let mut names = Vec::new();
            for entry in std::fs::read_dir(directory)? {
                names.push(entry?.file_name().to_string_lossy().into_owned());
            }
            Ok(names)
        },
        read_to_string: |path| std::fs::read_to_string(path),
        exists: |path| Path::new(path).exists(),
    }
}

fn inspect_tool(
    base_dir: &str,
    spec: &ToolSpec,
    running_hub: Option<&str>,
    running_agent: Option<&str>,
    read_fs: &ReadFs,
) -> Option<Value> {
    let directory = path_string(Path::new(base_dir).join("tools").join(&spec.name));
    let names = match (read_fs.read_dir)(&directory) {
        Ok(names) => names,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(_) => return None,
    };
    let mut installed_versions = Vec::new();
    for version in names {
        if !VERSION_PATTERN
            .as_ref()
            .is_some_and(|pattern| pattern.is_match(&version))
        {
            continue;
        }
        let spec_with_version = ToolSpec {
            name: spec.name.clone(),
            version: version.clone(),
            entry: spec.entry.clone(),
        };
        let paths = tool_paths(base_dir, &spec_with_version);
        let sentinel = match (read_fs.read_to_string)(&paths.sentinel_path) {
            Ok(sentinel) => Some(sentinel),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return None,
        };
        if sentinel
            .as_deref()
            .is_some_and(|sentinel| sentinel.trim() == version)
            && (read_fs.exists)(&paths.entry_path)
        {
            installed_versions.push(version);
        }
    }
    installed_versions.sort();
    let running_version = if spec.name == DEVICE_HUB_PACKAGE {
        running_hub
    } else {
        running_agent
    };
    Some(json!({
        "requiredVersion": spec.version,
        "installedVersions": installed_versions,
        "runningVersion": running_version,
    }))
}

fn device_tool_versions_with_fs(
    base_dir: &str,
    running_hub: Option<&str>,
    running_agent: Option<&str>,
    read_fs: &ReadFs,
) -> Option<Value> {
    let hub = inspect_tool(base_dir, &HUB_SPEC, running_hub, running_agent, read_fs)?;
    let agent = inspect_tool(
        base_dir,
        &AGENT_DEVICE_SPEC,
        running_hub,
        running_agent,
        read_fs,
    )?;
    Some(json!({ "hub": hub, "agent": agent }))
}

/// `deviceToolVersions`. JSON shapes match the contract's `DeviceToolVersions`; the type is not
/// generated in `ortres-types` yet.
pub fn device_tool_versions(
    base_dir: &str,
    running_hub: Option<&str>,
    running_agent: Option<&str>,
) -> Option<Value> {
    let read_fs = default_read_fs();
    device_tool_versions_with_fs(base_dir, running_hub, running_agent, &read_fs)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use futures::future::BoxFuture;
    use futures::stream::{BoxStream, StreamExt};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::process_runner::{self, ChildProcessHandle, ChildProcessSpawner};

    struct FakeHandle {
        code: i32,
    }

    impl ChildProcessHandle for FakeHandle {
        fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            futures::stream::empty().boxed()
        }

        fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            futures::stream::empty().boxed()
        }

        fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
            Box::pin(async { Ok(()) })
        }

        fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
            let code = self.code;
            Box::pin(async move { Ok(code) })
        }
    }

    struct FakeSpawner {
        code: i32,
    }

    impl ChildProcessSpawner for FakeSpawner {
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
            let handle: Arc<dyn ChildProcessHandle> = Arc::new(FakeHandle { code: self.code });
            Box::pin(async move { Ok(handle) })
        }
    }

    fn runner_with_code(code: i32) -> ProcessRunner {
        process_runner::make(
            Arc::new(FakeSpawner { code }),
            "linux",
            HashMap::new(),
            None,
        )
    }

    #[tokio::test]
    async fn failed_installation_cleans_staging_and_exposes_only_a_safe_failure_message() {
        let directory = tempfile::tempdir().unwrap();
        let base_dir = directory.path().to_string_lossy().into_owned();
        let runner = runner_with_code(1);
        let error = ensure_device_hub(&base_dir, &runner)
            .await
            .expect_err("failed install");
        assert_eq!(
            error.message(),
            "Installing expo-device-hub failed while running npm install (exit code 1)."
        );
        assert_eq!(
            error.cause,
            Some(json!({
                "code": 1,
                "stdout": "",
                "stderr": "",
                "timedOut": false,
                "stdoutTruncated": false,
                "stderrTruncated": false,
                "stdoutInvalidUtf8": false,
                "stderrInvalidUtf8": false,
            }))
        );
        assert!(!is_device_hub_installed(&base_dir));
        let tools_dir = Path::new(&base_dir).join("tools").join("expo-device-hub");
        assert_eq!(std::fs::read_dir(tools_dir).unwrap().count(), 0);
    }

    #[test]
    fn inventory_reports_only_completed_versions_without_installing_the_required_version() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().to_string_lossy().into_owned();
        for (version, sentinel) in [
            ("0.9.0", "0.9.0"),
            (DEVICE_HUB_VERSION, "wrong"),
            (".staging-123", ".staging-123"),
        ] {
            let dir = Path::new(&base)
                .join("tools")
                .join("expo-device-hub")
                .join(version);
            let server_dir = dir
                .join("node_modules")
                .join("expo-device-hub")
                .join("dist")
                .join("server");
            std::fs::create_dir_all(&server_dir).unwrap();
            std::fs::write(server_dir.join("cli.mjs"), "").unwrap();
            std::fs::write(dir.join(".install-complete"), sentinel).unwrap();
        }
        let tools = device_tool_versions(&base, None, None).expect("tools");
        assert_eq!(
            tools["hub"],
            json!({
                "requiredVersion": DEVICE_HUB_VERSION,
                "installedVersions": ["0.9.0"],
                "runningVersion": Value::Null,
            })
        );
        assert_eq!(
            tools["agent"]["installedVersions"],
            json!(Vec::<String>::new())
        );
        assert!(!is_device_hub_installed(&base));
    }

    #[test]
    fn unreadable_inventory_stays_unknown_instead_of_reporting_no_installs() {
        let read_fs = ReadFs {
            read_dir: |_| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "denied",
                ))
            },
            read_to_string: |_| Err(std::io::Error::other("unreadable")),
            exists: |_| false,
        };
        assert_eq!(
            device_tool_versions_with_fs("/unreadable", None, None, &read_fs),
            None
        );
    }
}
