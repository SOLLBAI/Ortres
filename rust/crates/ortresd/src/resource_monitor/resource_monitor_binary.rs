#![allow(dead_code)]

//! Port of `apps/server/src/resourceMonitor/ResourceMonitorBinary.ts`.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceMonitorBinaryUnsupported {
    #[serde(rename = "_tag")]
    pub tag: String,
    pub platform: String,
    pub architecture: String,
}

impl ResourceMonitorBinaryUnsupported {
    pub fn new(platform: &str, architecture: &str) -> Self {
        Self {
            tag: "ResourceMonitorBinaryUnsupported".to_owned(),
            platform: platform.to_owned(),
            architecture: architecture.to_owned(),
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Resource monitoring is unsupported on {}/{}.",
            self.platform, self.architecture
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceMonitorBinaryNotFound {
    #[serde(rename = "_tag")]
    pub tag: String,
    pub platform: String,
    pub architecture: String,
    pub candidates: Vec<String>,
}

impl ResourceMonitorBinaryNotFound {
    pub fn new(platform: &str, architecture: &str, candidates: Vec<String>) -> Self {
        Self {
            tag: "ResourceMonitorBinaryNotFound".to_owned(),
            platform: platform.to_owned(),
            architecture: architecture.to_owned(),
            candidates,
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Resource monitor binary was not found for {}/{}.",
            self.platform, self.architecture
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceMonitorBinaryNotExecutable {
    #[serde(rename = "_tag")]
    pub tag: String,
    pub path: String,
    pub mode: u32,
}

impl ResourceMonitorBinaryNotExecutable {
    pub fn new(path: &str, mode: u32) -> Self {
        Self {
            tag: "ResourceMonitorBinaryNotExecutable".to_owned(),
            path: path.to_owned(),
            mode,
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Resource monitor binary at '{}' is not executable.",
            self.path
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ResourceMonitorBinaryError {
    Unsupported(ResourceMonitorBinaryUnsupported),
    NotFound(ResourceMonitorBinaryNotFound),
    NotExecutable(ResourceMonitorBinaryNotExecutable),
}

impl ResourceMonitorBinaryError {
    pub fn tag(&self) -> &str {
        match self {
            Self::Unsupported(error) => &error.tag,
            Self::NotFound(error) => &error.tag,
            Self::NotExecutable(error) => &error.tag,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Unsupported(error) => error.message(),
            Self::NotFound(error) => error.message(),
            Self::NotExecutable(error) => error.message(),
        }
    }
}

impl std::fmt::Display for ResourceMonitorBinaryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for ResourceMonitorBinaryError {}

pub fn binary_name(platform: &str) -> String {
    if platform == "win32" {
        "t3-resource-monitor.exe".to_owned()
    } else {
        "t3-resource-monitor".to_owned()
    }
}

pub fn resource_monitor_platform_key(platform: &str, architecture: &str) -> Option<String> {
    if !matches!(platform, "darwin" | "linux" | "win32") || !matches!(architecture, "arm64" | "x64")
    {
        return None;
    }
    Some(format!("{platform}-{architecture}"))
}

pub fn resource_monitor_rust_target(
    platform: &str,
    architecture: &str,
    linux_libc: Option<&str>,
) -> Option<String> {
    if platform == "darwin" {
        return match architecture {
            "arm64" => Some("aarch64-apple-darwin".to_owned()),
            "x64" => Some("x86_64-apple-darwin".to_owned()),
            _ => None,
        };
    }
    if platform == "linux" {
        if linux_libc != Some("gnu") {
            return None;
        }
        return match architecture {
            "arm64" => Some("aarch64-unknown-linux-gnu".to_owned()),
            "x64" => Some("x86_64-unknown-linux-gnu".to_owned()),
            _ => None,
        };
    }
    if platform == "win32" {
        return match architecture {
            "arm64" => Some("aarch64-pc-windows-msvc".to_owned()),
            "x64" => Some("x86_64-pc-windows-msvc".to_owned()),
            _ => None,
        };
    }
    None
}

fn resolve_path(module_directory: &str, relative: &str) -> String {
    let joined = Path::new(module_directory).join(relative);
    let mut result = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            other => result.push(other.as_os_str()),
        }
    }
    result.to_string_lossy().into_owned()
}

fn file_mode(metadata: &std::fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode()
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        0
    }
}

/// `ResourceMonitorBinary` service: the candidate list and the resolver over it.
#[derive(Debug, Clone)]
pub struct ResourceMonitorBinary {
    candidates: Vec<String>,
    platform: String,
    architecture: String,
    environment: Arc<std::sync::Mutex<HashMap<String, String>>>,
    unsupported: bool,
}

impl ResourceMonitorBinary {
    /// Resolves the first existing, executable candidate and records it in
    /// `T3_RESOURCE_MONITOR_PATH` for provider harnesses when it is not already set.
    pub fn resolve(&self) -> Result<String, ResourceMonitorBinaryError> {
        if self.unsupported {
            return Err(ResourceMonitorBinaryError::Unsupported(
                ResourceMonitorBinaryUnsupported::new(&self.platform, &self.architecture),
            ));
        }
        for candidate in &self.candidates {
            if !Path::new(candidate).exists() {
                continue;
            }
            if let Ok(metadata) = std::fs::metadata(candidate) {
                let mode = file_mode(&metadata);
                let unusable =
                    metadata.is_dir() || (self.platform != "win32" && (mode & 0o111) == 0);
                if unusable {
                    return Err(ResourceMonitorBinaryError::NotExecutable(
                        ResourceMonitorBinaryNotExecutable::new(candidate, mode),
                    ));
                }
            }
            if let Ok(mut environment) = self.environment.lock() {
                environment
                    .entry("T3_RESOURCE_MONITOR_PATH".to_owned())
                    .or_insert_with(|| candidate.clone());
            }
            return Ok(candidate.clone());
        }
        Err(ResourceMonitorBinaryError::NotFound(
            ResourceMonitorBinaryNotFound::new(
                &self.platform,
                &self.architecture,
                self.candidates.clone(),
            ),
        ))
    }

    /// The observed `T3_RESOURCE_MONITOR_PATH` value (tests and env handoff).
    pub fn environment_value(&self, key: &str) -> Option<String> {
        self.environment
            .lock()
            .ok()
            .and_then(|environment| environment.get(key).cloned())
    }
}

/// `make`. Explicit inputs replace the Effect services: `resource_monitor_path` is the config
/// value, `module_directory` is `import.meta.dirname` (the resourceMonitor directory or dist).
#[allow(clippy::too_many_arguments)]
pub fn make(
    resource_monitor_path: Option<&str>,
    platform: &str,
    architecture: &str,
    linux_libc: Option<&str>,
    environment: &HashMap<String, String>,
    module_directory: &str,
) -> ResourceMonitorBinary {
    let executable_name = binary_name(platform);
    let platform_key = resource_monitor_platform_key(platform, architecture);
    let rust_target = resource_monitor_rust_target(platform, architecture, linux_libc);
    let mut override_candidates: Vec<String> = Vec::new();
    if let Some(path) = environment.get("ORTRES_RESOURCE_MONITOR_PATH")
        && !path.is_empty()
    {
        override_candidates.push(path.clone());
    }
    if let Some(path) = resource_monitor_path
        && !path.is_empty()
    {
        override_candidates.push(path.to_owned());
    }
    let cargo_output_directories: Vec<PathBuf> = match &rust_target {
        None => Vec::new(),
        Some(rust_target) => vec![
            Path::new("target").join(rust_target).join("release"),
            Path::new("target").join("release"),
            Path::new("target").join("debug"),
        ],
    };
    let crate_directories = [
        resolve_path(module_directory, "../../../../native/resource-monitor"),
        resolve_path(module_directory, "../../../native/resource-monitor"),
    ];
    let source_candidates: Vec<String> = crate_directories
        .iter()
        .flat_map(|crate_directory| {
            let executable_name = executable_name.clone();
            cargo_output_directories.iter().map(move |directory| {
                Path::new(crate_directory)
                    .join(directory)
                    .join(&executable_name)
                    .to_string_lossy()
                    .into_owned()
            })
        })
        .collect();
    let bundled_candidates: Vec<String> = if platform_key.is_none() || rust_target.is_none() {
        Vec::new()
    } else {
        let mut bundled = vec![
            Path::new(module_directory)
                .join("resource-monitor")
                .join(platform_key.as_deref().unwrap_or_default())
                .join(&executable_name)
                .to_string_lossy()
                .into_owned(),
            Path::new(module_directory)
                .join("resource-monitor")
                .join(&executable_name)
                .to_string_lossy()
                .into_owned(),
            resolve_path(
                module_directory,
                &format!("../resource-monitor/{executable_name}"),
            ),
        ];
        bundled.extend(source_candidates);
        bundled
    };

    let unsupported = override_candidates.is_empty() && bundled_candidates.is_empty();
    let candidates = if unsupported {
        Vec::new()
    } else {
        let mut candidates = override_candidates;
        candidates.extend(bundled_candidates);
        candidates
    };
    ResourceMonitorBinary {
        candidates,
        platform: platform.to_owned(),
        architecture: architecture.to_owned(),
        environment: Arc::new(std::sync::Mutex::new(environment.clone())),
        unsupported,
    }
}

/// The `layer` value.
pub fn layer(
    resource_monitor_path: Option<&str>,
    platform: &str,
    architecture: &str,
    linux_libc: Option<&str>,
    environment: &HashMap<String, String>,
    module_directory: &str,
) -> ResourceMonitorBinary {
    make(
        resource_monitor_path,
        platform,
        architecture,
        linux_libc,
        environment,
        module_directory,
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ortres-resource-monitor-binary-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn env_with_override(path: &Path) -> HashMap<String, String> {
        let mut environment = HashMap::new();
        environment.insert(
            "ORTRES_RESOURCE_MONITOR_PATH".to_owned(),
            path.to_string_lossy().into_owned(),
        );
        environment
    }

    #[cfg(unix)]
    fn chmod(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn resolves_an_executable_override_on_an_unsupported_platform() {
        let base_dir = temp_dir("override-unsupported");
        let binary_path = base_dir.join("custom-resource-monitor");
        std::fs::write(&binary_path, "binary").unwrap();
        chmod(&binary_path, 0o755);
        let environment = env_with_override(&binary_path);
        let service = make(
            None,
            "freebsd",
            "ia32",
            None,
            &environment,
            base_dir.to_string_lossy().as_ref(),
        );
        assert_eq!(
            service.resolve().unwrap(),
            binary_path.to_string_lossy().into_owned()
        );
        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn rejects_a_non_executable_posix_override() {
        let base_dir = temp_dir("override-nonexec");
        let binary_path = base_dir.join("t3-resource-monitor");
        std::fs::write(&binary_path, "binary").unwrap();
        #[cfg(unix)]
        chmod(&binary_path, 0o644);
        let environment = env_with_override(&binary_path);
        let service = make(
            None,
            "linux",
            "x64",
            Some("gnu"),
            &environment,
            base_dir.to_string_lossy().as_ref(),
        );
        let error = service.resolve().unwrap_err();
        assert!(matches!(
            error,
            ResourceMonitorBinaryError::NotExecutable(_)
        ));
        if let ResourceMonitorBinaryError::NotExecutable(error) = error {
            assert_eq!(error.path, binary_path.to_string_lossy());
        }
        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn rejects_a_directory_override() {
        let base_dir = temp_dir("override-directory");
        let environment = env_with_override(&base_dir);
        let service = make(
            None,
            "win32",
            "arm64",
            None,
            &environment,
            base_dir.to_string_lossy().as_ref(),
        );
        let error = service.resolve().unwrap_err();
        assert!(matches!(
            error,
            ResourceMonitorBinaryError::NotExecutable(_)
        ));
        if let ResourceMonitorBinaryError::NotExecutable(error) = error {
            assert_eq!(error.path, base_dir.to_string_lossy());
        }
        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    fn resolves_cargo_binaries_from_the_built_server_layout() {
        for profile in ["release", "debug"] {
            let base_dir = temp_dir(&format!("layout-{profile}"));
            let project_directory = base_dir.join("repo");
            let dist_directory = project_directory.join("apps").join("server").join("dist");
            let binary_directory = project_directory
                .join("native")
                .join("resource-monitor")
                .join("target")
                .join(profile);
            let binary_path = binary_directory.join("t3-resource-monitor.exe");
            std::fs::create_dir_all(&dist_directory).unwrap();
            std::fs::create_dir_all(&binary_directory).unwrap();
            std::fs::write(&binary_path, "binary").unwrap();
            let environment = HashMap::new();
            let service = make(
                None,
                "win32",
                "arm64",
                None,
                &environment,
                dist_directory.to_string_lossy().as_ref(),
            );
            assert_eq!(
                service.resolve().unwrap(),
                binary_path.to_string_lossy().into_owned()
            );
            let _ = std::fs::remove_dir_all(&base_dir);
        }
    }

    #[test]
    fn rejects_bundled_glibc_binaries_on_musl_linux_hosts() {
        let base_dir = temp_dir("musl");
        let environment = HashMap::new();
        let service = make(
            None,
            "linux",
            "x64",
            Some("musl"),
            &environment,
            base_dir.to_string_lossy().as_ref(),
        );
        let error = service.resolve().unwrap_err();
        assert!(matches!(error, ResourceMonitorBinaryError::Unsupported(_)));
        assert_eq!(
            error.message(),
            "Resource monitoring is unsupported on linux/x64."
        );
        let _ = std::fs::remove_dir_all(&base_dir);
    }
}
