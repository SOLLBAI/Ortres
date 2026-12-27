#![allow(dead_code)]
//! Port of `packages/shared/src/nodeRuntime.ts`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::host_process;
use crate::shell::{CommandResolutionCache, resolve_command_path_for_platform};

/// `NodeRuntimeFeature`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeRuntimeFeature {
    LocalDeviceSupport,
    DeviceAutomation,
    Antigravity,
    AntigravitySignIn,
}

impl NodeRuntimeFeature {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalDeviceSupport => "Local device support",
            Self::DeviceAutomation => "Device automation",
            Self::Antigravity => "Antigravity",
            Self::AntigravitySignIn => "Antigravity sign-in",
        }
    }
}

/// `nodeRuntimeUnavailableMessage`.
pub fn node_runtime_unavailable_message(feature: NodeRuntimeFeature) -> String {
    format!(
        "{} requires Node.js. Install Node.js and make sure node is on PATH, then retry.",
        feature.as_str()
    )
}

/// `NodeRuntimeUnavailableError`.
#[derive(Debug, thiserror::Error)]
#[error("{}", node_runtime_unavailable_message(*.feature))]
pub struct NodeRuntimeUnavailableError {
    pub feature: NodeRuntimeFeature,
    #[source]
    pub cause: Option<std::io::Error>,
}

/// `SelfInvocation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfInvocation {
    pub command: String,
    /// Absolute script entrypoint; `None` for packaged binaries, which dispatch subcommands from argv[2].
    pub entrypoint: Option<String>,
}

/// The `HostProcess` references these functions read.
#[derive(Debug, Clone)]
pub struct HostProcess {
    pub executable_path: String,
    pub is_executable: bool,
    pub arguments: Vec<String>,
    pub platform: String,
    pub environment: HashMap<String, String>,
}

impl HostProcess {
    /// The values of the running process.
    pub fn current() -> Self {
        Self {
            executable_path: host_process::executable_path(),
            is_executable: host_process::is_executable(),
            arguments: host_process::arguments(),
            platform: host_process::platform().to_owned(),
            environment: host_process::environment()
                .into_iter()
                .filter_map(|(name, value)| value.map(|value| (name, value)))
                .collect(),
        }
    }
}

/// `path.resolve` on this host.
fn resolve_path(value: &str) -> String {
    let absolute = std::path::absolute(value).unwrap_or_else(|_| PathBuf::from(value));
    let text = absolute.to_string_lossy().into_owned();
    if cfg!(windows) {
        text
    } else {
        ortres_paths::normalize_posix_path(&text)
    }
}

/// Packaged binaries repeat the binary at argv[1]; callers must not assemble execPath/argv[1] themselves.
pub fn resolve_self_invocation(host: &HostProcess) -> SelfInvocation {
    let command = host.executable_path.clone();
    if host.is_executable {
        return SelfInvocation {
            command,
            entrypoint: None,
        };
    }
    // Children spawn from their own working directory, so the script path must be absolute.
    SelfInvocation {
        command,
        entrypoint: host.arguments.get(1).map(|entry| resolve_path(entry)),
    }
}

/// `selfInvocationArgs`.
pub fn self_invocation_args(invocation: &SelfInvocation, args: &[String]) -> Vec<String> {
    invocation
        .entrypoint
        .iter()
        .chain(args.iter())
        .cloned()
        .collect()
}

/// `fs.realPath`, without the verbatim prefix `canonicalize` adds on Windows.
pub fn real_path(value: &str) -> std::io::Result<String> {
    let text = std::fs::canonicalize(value)?.to_string_lossy().into_owned();
    if !cfg!(windows) {
        return Ok(text);
    }
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return Ok(format!(r"\\{share}"));
    }
    Ok(text
        .strip_prefix(r"\\?\")
        .map(str::to_owned)
        .unwrap_or(text))
}

/// Whether both paths have the same `dev` and a known, equal `ino`.
#[cfg(unix)]
fn is_same_file(left: &Path, right: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(left), std::fs::metadata(right)) {
        (Ok(left), Ok(right)) => {
            left.dev() == right.dev() && left.ino() > 0 && left.ino() == right.ino()
        }
        _ => false,
    }
}

/// Stable Rust does not expose the Windows file index, so `fsutil` reads it. Hard links share
/// their size and write time, so the process only runs for files where those already match.
#[cfg(windows)]
fn is_same_file(left: &Path, right: &Path) -> bool {
    let (Ok(left_info), Ok(right_info)) = (std::fs::metadata(left), std::fs::metadata(right))
    else {
        return false;
    };
    if left_info.len() != right_info.len()
        || left_info.modified().ok() != right_info.modified().ok()
    {
        return false;
    }
    let volume = |path: &Path| {
        std::fs::canonicalize(path).ok().and_then(|path| {
            path.components()
                .next()
                .map(|part| part.as_os_str().to_owned())
        })
    };
    if volume(left) != volume(right) {
        return false;
    }
    let left_id = windows_file_id(left);
    left_id.is_some() && left_id == windows_file_id(right)
}

#[cfg(windows)]
fn windows_file_id(path: &Path) -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let fsutil = crate::windows_system::windows_system32_path(
        &|name| std::env::var(name).ok(),
        "fsutil.exe",
    );
    let output = std::process::Command::new(fsutil)
        .args(["file", "queryfileid"])
        .arg(std::fs::canonicalize(path).ok()?)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    // The label is localized; the id is the only hexadecimal token.
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .find_map(|token| {
            let digits = token.strip_prefix("0x")?;
            (digits.bytes().all(|byte| byte.is_ascii_hexdigit())
                && digits.bytes().any(|byte| byte != b'0'))
            .then(|| digits.to_owned())
        })
}

/// `resolveNodeExecutable`; `environment` defaults to the host's own.
pub fn resolve_node_executable(
    feature: NodeRuntimeFeature,
    environment: Option<&HashMap<String, String>>,
    host: &HostProcess,
) -> Result<String, NodeRuntimeUnavailableError> {
    let unavailable = |cause| NodeRuntimeUnavailableError { feature, cause };
    let executable_path = &host.executable_path;
    if !host.is_executable {
        return Ok(executable_path.clone());
    }

    let mut env = environment.unwrap_or(&host.environment).clone();
    let is_windows = host.platform == "win32";
    if is_windows {
        env.insert("PATHEXT".to_owned(), ".EXE".to_owned());
    }
    let mut cache = CommandResolutionCache::new();
    let Some(resolved_node_path) = resolve_command_path_for_platform(
        if is_windows { "node.exe" } else { "node" },
        &host.platform,
        &env,
        &mut cache,
        0,
    ) else {
        return Err(unavailable(None));
    };
    let node_path = resolve_path(&resolved_node_path);
    let resolved_path = real_path(&node_path).map_err(|cause| unavailable(Some(cause)))?;
    if resolved_path == *executable_path
        || is_same_file(Path::new(executable_path), Path::new(&node_path))
    {
        return Err(unavailable(None));
    }
    // Launchers such as Vite+ dispatch by argv[0]; keep the node name intact.
    Ok(node_path)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNT: AtomicUsize = AtomicUsize::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "ortres-node-runtime-{}-{}",
                std::process::id(),
                COUNT.fetch_add(1, Ordering::SeqCst)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(PathBuf::from(real_path(&dir.to_string_lossy()).unwrap()))
        }

        fn path(&self, name: &str) -> String {
            self.0.join(name).to_string_lossy().into_owned()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const NODE: &str = if cfg!(windows) { "node.exe" } else { "node" };

    fn host(executable_path: &str, is_executable: bool) -> HostProcess {
        HostProcess {
            executable_path: executable_path.to_owned(),
            is_executable,
            arguments: vec![
                executable_path.to_owned(),
                if is_executable {
                    executable_path.to_owned()
                } else {
                    "dist/bin.mjs".to_owned()
                },
                "serve".to_owned(),
            ],
            platform: host_process::platform().to_owned(),
            environment: HashMap::new(),
        }
    }

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn write_program(path: &str, content: &str) {
        std::fs::write(path, content).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn runs_the_entrypoint_script_with_the_current_runtime() {
        let invocation = resolve_self_invocation(&host("/runtime/node", false));
        assert_eq!(invocation.command, "/runtime/node");
        let entry = std::env::current_dir()
            .unwrap()
            .join("dist")
            .join("bin.mjs")
            .to_string_lossy()
            .into_owned();
        assert_eq!(invocation.entrypoint.as_deref(), Some(entry.as_str()));
        assert_eq!(
            self_invocation_args(&invocation, &["acp-mcp-bridge".to_owned()]),
            [entry, "acp-mcp-bridge".to_owned()]
        );
    }

    #[test]
    fn passes_subcommands_straight_to_the_standalone_executable() {
        let invocation = resolve_self_invocation(&host("/packaged/t3", true));
        assert_eq!(
            invocation,
            SelfInvocation {
                command: "/packaged/t3".to_owned(),
                entrypoint: None
            }
        );
        assert_eq!(
            self_invocation_args(&invocation, &["acp-mcp-bridge".to_owned()]),
            ["acp-mcp-bridge"]
        );
    }

    #[test]
    fn keeps_the_current_runtime_without_requiring_node_on_path() {
        for executable in ["/runtime/node", "/Applications/Ortres.app/Electron"] {
            assert_eq!(
                resolve_node_executable(
                    NodeRuntimeFeature::LocalDeviceSupport,
                    Some(&env(&[("PATH", "")])),
                    &host(executable, false)
                )
                .unwrap(),
                executable
            );
        }
    }

    // Covers "uses installed Node instead of the standalone T3 executable" as well.
    #[test]
    fn finds_a_newly_installed_runtime_immediately_after_a_failed_lookup() {
        let dir = TempDir::new();
        let env = env(&[("PATH", &dir.0.to_string_lossy())]);
        let host = host("/packaged/t3", true);
        let feature = NodeRuntimeFeature::LocalDeviceSupport;
        assert!(resolve_node_executable(feature, Some(&env), &host).is_err());
        let node = dir.path(NODE);
        write_program(&node, "node");
        assert_eq!(
            resolve_node_executable(feature, Some(&env), &host).unwrap(),
            node
        );
    }

    #[test]
    fn uses_node_exe_even_when_windows_batch_wrappers_appear_first_on_path() {
        let dir = TempDir::new();
        std::fs::create_dir(dir.0.join("wrappers")).unwrap();
        std::fs::create_dir(dir.0.join("runtime")).unwrap();
        let wrappers = dir.path("wrappers");
        let runtime = dir.path("runtime");
        write_program(&format!("{wrappers}/node.cmd"), "@echo off");
        write_program(&format!("{wrappers}/node.bat"), "@echo off");
        let node = dir
            .0
            .join("runtime")
            .join("node.exe")
            .to_string_lossy()
            .into_owned();
        write_program(&node, "node");
        let mut host = host("/packaged/t3", true);
        host.platform = "win32".to_owned();
        assert_eq!(
            resolve_node_executable(
                NodeRuntimeFeature::LocalDeviceSupport,
                Some(&env(&[
                    ("PATH", &format!("{wrappers};{runtime}")),
                    ("PATHEXT", ".CMD;.BAT")
                ])),
                &host
            )
            .unwrap(),
            node
        );
    }

    #[test]
    fn reports_install_guidance_when_windows_only_has_batch_runtime_wrappers() {
        let dir = TempDir::new();
        write_program(&dir.path("node.cmd"), "@echo off");
        write_program(&dir.path("node.bat"), "@echo off");
        let mut host = host("/packaged/t3", true);
        host.platform = "win32".to_owned();
        let error = resolve_node_executable(
            NodeRuntimeFeature::LocalDeviceSupport,
            Some(&env(&[
                ("PATH", &dir.0.to_string_lossy()),
                ("PATHEXT", ".CMD;.BAT;.EXE"),
            ])),
            &host,
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Local device support requires Node.js. Install Node.js and make sure node is on PATH, then retry."
        );
    }

    #[test]
    fn rejects_a_hard_linked_node_alias_pointing_back_at_the_standalone_app() {
        let dir = TempDir::new();
        let executable = dir.path(if cfg!(windows) { "t3.exe" } else { "t3" });
        write_program(&executable, "standalone executable fixture");
        std::fs::hard_link(&executable, dir.path(NODE)).unwrap();
        let error = resolve_node_executable(
            NodeRuntimeFeature::LocalDeviceSupport,
            Some(&env(&[("PATH", &dir.0.to_string_lossy())])),
            &host(&executable, true),
        )
        .unwrap_err();
        assert!(error.to_string().contains("Install Node.js"));
    }

    #[cfg(unix)]
    #[test]
    fn preserves_the_node_alias_and_rejects_one_pointing_back_at_the_app() {
        let dir = TempDir::new();
        let target = dir.path("real-node");
        write_program(&target, "node");
        let node = dir.path("node");
        std::os::unix::fs::symlink(&target, &node).unwrap();
        let env = env(&[("PATH", &dir.0.to_string_lossy())]);
        let feature = NodeRuntimeFeature::LocalDeviceSupport;
        assert_eq!(
            resolve_node_executable(feature, Some(&env), &host("/packaged/t3", true)).unwrap(),
            node
        );
        let error = resolve_node_executable(feature, Some(&env), &host(&target, true)).unwrap_err();
        assert!(error.to_string().contains("Install Node.js"));
    }
}
