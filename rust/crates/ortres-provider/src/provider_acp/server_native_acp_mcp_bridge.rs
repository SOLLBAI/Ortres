#![allow(dead_code)]
//! Port of `packages/provider-acp/src/server/nativeAcpMcpBridge.ts`.
//!
//! `native/acp-mcp-bridge`: the stdio MCP bridge ACP agents spawn per session, as a few-megabyte
//! binary instead of a Node runtime each. Missing binary -> Node bridge.

use std::path::Path;

use ortres_paths::{normalize_posix_path, normalize_win32_path};
use ortres_shared::host_process;
use ortres_shared::js_text::js_trim;

/// `ACP_MCP_BRIDGE_PATH_ENV`.
const ACP_MCP_BRIDGE_PATH_ENV: &str = "T3_ACP_MCP_BRIDGE_PATH";

/// Setting the override to this value keeps the Node bridge.
const NODE_ACP_MCP_BRIDGE: &str = "node";

/// `acpMcpBridgeExecutableName`.
fn acp_mcp_bridge_executable_name(platform: &str) -> &'static str {
    if platform == "win32" {
        "t3-acp-mcp-bridge.exe"
    } else {
        "t3-acp-mcp-bridge"
    }
}

/// `AcpMcpBridgeCandidateInput`. Every path is absolute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpMcpBridgeCandidateInput {
    pub platform: String,
    pub executable_path: String,
    /// The app's resources folder, when the server runs inside the app.
    pub resources_path: Option<String>,
    /// Folder of the running module (`import.meta.dirname`); for a Rust binary, the binary's own.
    pub module_directory: String,
}

/// Node's `path.join`, and `path.resolve` when `parts` starts with an absolute path.
fn join(platform: &str, parts: &[&str]) -> String {
    if platform == "win32" {
        normalize_win32_path(&parts.join("\\"))
    } else {
        normalize_posix_path(&parts.join("/"))
    }
}

/// Node's `path.dirname` of an absolute path.
fn dirname<'a>(platform: &str, path: &'a str) -> &'a str {
    let windows = platform == "win32";
    let is_separator = |c: char| c == '/' || (windows && c == '\\');
    match path.rfind(is_separator) {
        // The root keeps its separator.
        Some(index) if index == 0 || (windows && path[..index].ends_with(':')) => &path[..=index],
        Some(index) => &path[..index],
        None => ".",
    }
}

/// `acpMcpBridgeCandidates`: candidate executables, most specific first.
pub fn acp_mcp_bridge_candidates(input: &AcpMcpBridgeCandidateInput) -> Vec<String> {
    let executable = acp_mcp_bridge_executable_name(&input.platform);
    let join = |parts: &[&str]| join(&input.platform, parts);
    let executable_directory = dirname(&input.platform, &input.executable_path);
    let mut candidates = Vec::new();
    if let Some(resources_path) = input
        .resources_path
        .as_deref()
        .filter(|path| !path.is_empty())
    {
        candidates.push(join(&[resources_path, "acp-mcp-bridge", executable]));
    }
    // Packaged server: resources/{app,server}.asar/apps/server/dist -> resources/acp-mcp-bridge.
    candidates.push(join(&[
        &input.module_directory,
        "../../../../acp-mcp-bridge",
        executable,
    ]));
    candidates.push(join(&[
        executable_directory,
        "resources",
        "acp-mcp-bridge",
        executable,
    ]));
    candidates.push(join(&[
        executable_directory,
        "../Resources/acp-mcp-bridge",
        executable,
    ]));
    // rust/target/<profile> and rust/target/<triple>/<profile> both sit below the repo root, as
    // packages/provider-acp/src/server and apps/server/dist do.
    for bridge in [
        "../../../../native/acp-mcp-bridge",
        "../../../native/acp-mcp-bridge",
    ] {
        for profile in ["release", "debug"] {
            candidates.push(join(&[
                &input.module_directory,
                bridge,
                "target",
                profile,
                executable,
            ]));
        }
    }
    let mut seen = std::collections::HashSet::new();
    candidates.retain(|candidate| seen.insert(candidate.clone()));
    candidates
}

/// `currentResourcesPath`. Only Electron has `process.resourcesPath`; the installed app keeps
/// ortresd in `<resources>/ortresd` (`scripts/build-desktop-artifact.ts`).
fn current_resources_path(platform: &str, executable_path: &str) -> Option<String> {
    let directory = dirname(platform, executable_path);
    let resources = dirname(platform, directory);
    let name = directory.strip_prefix(resources)?;
    (name.trim_start_matches(['/', '\\']) == "ortresd").then(|| resources.to_owned())
}

/// The candidates of a server that runs from `executable_path`.
fn candidate_input(platform: &str, executable_path: &str) -> AcpMcpBridgeCandidateInput {
    AcpMcpBridgeCandidateInput {
        platform: platform.to_owned(),
        executable_path: executable_path.to_owned(),
        resources_path: current_resources_path(platform, executable_path),
        module_directory: dirname(platform, executable_path).to_owned(),
    }
}

fn find_native_acp_mcp_bridge(
    path_override: Option<&str>,
    platform: &str,
    executable_path: &str,
) -> Option<String> {
    let path_override = path_override.map(js_trim).filter(|path| !path.is_empty());
    let candidates = match path_override {
        Some(path) if path.to_lowercase() == NODE_ACP_MCP_BRIDGE => return None,
        Some(path) => vec![path.to_owned()],
        None => acp_mcp_bridge_candidates(&candidate_input(platform, executable_path)),
    };
    candidates
        .into_iter()
        .find(|candidate| Path::new(candidate).is_file())
}

/// `resolveNativeAcpMcpBridge`: the native bridge to spawn, or `None` to keep the Node
/// `acp-mcp-bridge` subcommand. Reads the disk.
pub fn resolve_native_acp_mcp_bridge() -> Option<String> {
    let path_override = std::env::var_os(ACP_MCP_BRIDGE_PATH_ENV);
    find_native_acp_mcp_bridge(
        path_override
            .as_deref()
            .map(std::ffi::OsStr::to_string_lossy)
            .as_deref(),
        host_process::platform(),
        &host_process::executable_path(),
    )
}

// The two `acpMcpContext` cases of nativeAcpMcpBridge.test.ts are in
// server_adapter/acp_mcp_call_launcher.rs.
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn looks_in_the_packaged_resources_before_the_cargo_output() {
        let candidates = acp_mcp_bridge_candidates(&AcpMcpBridgeCandidateInput {
            platform: "linux".to_owned(),
            executable_path: "/opt/m3/m3-code".to_owned(),
            resources_path: Some("/opt/m3/resources".to_owned()),
            module_directory: "/opt/m3/resources/server.asar/apps/server/dist".to_owned(),
        });
        // The packaged server's own path is the first one again, so it is listed once.
        assert_eq!(
            candidates,
            [
                "/opt/m3/resources/acp-mcp-bridge/t3-acp-mcp-bridge",
                "/opt/Resources/acp-mcp-bridge/t3-acp-mcp-bridge",
                "/opt/m3/resources/native/acp-mcp-bridge/target/release/t3-acp-mcp-bridge",
                "/opt/m3/resources/native/acp-mcp-bridge/target/debug/t3-acp-mcp-bridge",
                "/opt/m3/resources/server.asar/native/acp-mcp-bridge/target/release/t3-acp-mcp-bridge",
                "/opt/m3/resources/server.asar/native/acp-mcp-bridge/target/debug/t3-acp-mcp-bridge",
            ]
        );
    }

    #[test]
    fn an_installed_ortresd_finds_the_bridge_in_the_apps_resources() {
        for (platform, executable, expected) in [
            (
                "win32",
                r"C:\Apps\Ortres\resources\ortresd\ortresd.exe",
                r"C:\Apps\Ortres\resources\acp-mcp-bridge\t3-acp-mcp-bridge.exe",
            ),
            (
                "darwin",
                "/Applications/Ortres.app/Contents/Resources/ortresd/ortresd",
                "/Applications/Ortres.app/Contents/Resources/acp-mcp-bridge/t3-acp-mcp-bridge",
            ),
        ] {
            let candidates = acp_mcp_bridge_candidates(&candidate_input(platform, executable));
            assert_eq!(candidates[0], expected);
        }
        assert_eq!(current_resources_path("linux", "/usr/bin/ortresd"), None);
        assert_eq!(current_resources_path("linux", "/ortresd"), None);
    }

    fn write(root: &Path, relative: &str) -> PathBuf {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "").unwrap();
        path
    }

    #[test]
    fn a_development_build_is_found_from_the_binary_not_the_working_folder() {
        let platform = host_process::platform();
        let bridge = acp_mcp_bridge_executable_name(platform);
        for target in ["rust/target/debug", "rust/target/some-triple/release"] {
            let repo = tempfile::tempdir().unwrap();
            let ortresd = write(repo.path(), &format!("{target}/ortresd"));
            let find = || find_native_acp_mcp_bridge(None, platform, ortresd.to_str().unwrap());
            assert_eq!(find(), None);
            let crate_output = "native/acp-mcp-bridge/target";
            let debug = write(repo.path(), &format!("{crate_output}/debug/{bridge}"));
            assert_eq!(
                fs::canonicalize(find().unwrap()).unwrap(),
                fs::canonicalize(debug).unwrap()
            );
            let release = write(repo.path(), &format!("{crate_output}/release/{bridge}"));
            assert_eq!(
                fs::canonicalize(find().unwrap()).unwrap(),
                fs::canonicalize(release).unwrap()
            );
        }
    }

    #[test]
    fn an_override_replaces_the_candidates() {
        let platform = host_process::platform();
        let app = tempfile::tempdir().unwrap();
        let bridge = acp_mcp_bridge_executable_name(platform);
        write(app.path(), &format!("resources/acp-mcp-bridge/{bridge}"));
        let own = write(app.path(), "own-bridge");
        let own = own.to_str().unwrap();
        let padded = format!(" {own} ");
        let ortresd = app.path().join("resources").join("ortresd").join("ortresd");
        let find = |path_override| {
            find_native_acp_mcp_bridge(path_override, platform, ortresd.to_str().unwrap())
        };
        assert!(find(None).is_some());
        assert!(find(Some("  ")).is_some());
        assert_eq!(find(Some(&padded)).as_deref(), Some(own));
        assert_eq!(find(Some(" Node ")), None);
        // A missing file or a folder keeps the Node bridge.
        assert_eq!(find(Some("/missing/bridge")), None);
        assert_eq!(find(app.path().to_str()), None);
    }
}
