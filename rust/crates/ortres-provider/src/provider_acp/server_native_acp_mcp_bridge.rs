#![allow(dead_code)]
//! Ported from `packages/provider-acp/src/server/nativeAcpMcpBridge.ts`.

use std::path::{Path, PathBuf};

/// `ACP_MCP_BRIDGE_PATH_ENV`.
pub const ACP_MCP_BRIDGE_PATH_ENV: &str = "T3_ACP_MCP_BRIDGE_PATH";

/// Setting the override to this value keeps the Node bridge.
pub const NODE_ACP_MCP_BRIDGE: &str = "node";

/// `acpMcpBridgeExecutableName`.
fn acp_mcp_bridge_executable_name(platform: &str) -> String {
    if platform == "win32" {
        "t3-acp-mcp-bridge.exe".to_string()
    } else {
        "t3-acp-mcp-bridge".to_string()
    }
}

/// `AcpMcpBridgeCandidateInput`.
pub struct AcpMcpBridgeCandidateInput {
    pub platform: String,
    pub executable_path: String,
    /// Electron's `process.resourcesPath`, when the server runs inside the app.
    pub resources_path: Option<String>,
    /// Directory of the running module (`import.meta.dirname`).
    pub module_directory: String,
}

/// `acpMcpBridgeCandidates`: Candidate executables, most specific first.
pub fn acp_mcp_bridge_candidates(input: &AcpMcpBridgeCandidateInput) -> Vec<String> {
    let executable = acp_mcp_bridge_executable_name(&input.platform);
    let mut bundled = Vec::new();

    // Bundled candidates
    if let Some(ref resources_path) = input.resources_path {
        let candidate = Path::new(resources_path)
            .join("acp-mcp-bridge")
            .join(&executable);
        bundled.push(candidate.to_string_lossy().to_string());
    }

    // Packaged server: resources/{app,server}.asar/apps/server/dist -> resources/acp-mcp-bridge
    let candidate = Path::new(&input.module_directory)
        .join("../../../../acp-mcp-bridge")
        .join(&executable);
    bundled.push(candidate.to_string_lossy().to_string());

    let exec_dir = Path::new(&input.executable_path)
        .parent()
        .unwrap_or(Path::new(""));
    let candidate = exec_dir
        .join("resources")
        .join("acp-mcp-bridge")
        .join(&executable);
    bundled.push(candidate.to_string_lossy().to_string());

    let candidate = exec_dir
        .join("..")
        .join("Resources")
        .join("acp-mcp-bridge")
        .join(&executable);
    bundled.push(candidate.to_string_lossy().to_string());

    // Development candidates: packages/provider-acp/src/server and apps/server/dist both sit below the repo root
    let mut development = Vec::new();
    let crate_dirs = vec![
        Path::new(&input.module_directory)
            .join("../../../../native/acp-mcp-bridge"),
        Path::new(&input.module_directory)
            .join("../../../native/acp-mcp-bridge"),
    ];

    for crate_dir in &crate_dirs {
        for profile in &["release", "debug"] {
            let candidate = crate_dir.join("target").join(profile).join(&executable);
            development.push(candidate.to_string_lossy().to_string());
        }
    }

    // Deduplicate while preserving order
    let mut result = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for path in bundled.into_iter().chain(development) {
        if seen.insert(path.clone()) {
            result.push(path);
        }
    }
    result
}

/// `currentResourcesPath`.
fn current_resources_path() -> Option<String> {
    // In Rust, we don't have Electron's process.resourcesPath directly
    // This would need to be provided by the Electron host or set via environment
    // For now, we'll check an environment variable as a fallback
    std::env::var("ELECTRON_RESOURCES_PATH")
        .ok()
        .filter(|s| !s.is_empty())
}

/// `resolveNativeAcpMcpBridge`: The native bridge to spawn, or undefined to keep the Node `acp-mcp-bridge` subcommand.
///
/// Note: This is a synchronous port of the Effect.fn generator. In the actual Rust implementation,
/// this would typically be async, but for this port we're keeping it synchronous to match the
/// test requirements and keep it simple.
pub fn resolve_native_acp_mcp_bridge() -> Option<String> {
    // Check environment override
    let override_value = std::env::var(ACP_MCP_BRIDGE_PATH_ENV)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if let Some(ref override_path) = override_value {
        if override_path.to_lowercase() == NODE_ACP_MCP_BRIDGE {
            return None;
        }
        // If override is set, check if it exists and is a file
        let path = Path::new(override_path);
        if path.is_file() {
            return Some(override_path.clone());
        }
        return None;
    }

    // Generate candidates
    let platform = ortres_shared::host_process::platform().to_string();
    let executable_path = std::env::current_exe()
        .ok()?
        .to_string_lossy()
        .to_string();

    // In a real implementation, module_directory would be determined differently
    // For now, we'll use a placeholder that makes the candidates work
    let module_directory = std::env::current_dir()
        .ok()?
        .join("packages/provider-acp/src/server")
        .to_string_lossy()
        .to_string();

    let input = AcpMcpBridgeCandidateInput {
        platform,
        executable_path,
        resources_path: current_resources_path(),
        module_directory,
    };

    let candidates = acp_mcp_bridge_candidates(&input);

    // Find first candidate that exists and is a file
    for candidate in candidates {
        let path = Path::new(&candidate);
        if path.is_file() {
            return Some(candidate);
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_acp_mcp_bridge_executable_name() {
        assert_eq!(
            acp_mcp_bridge_executable_name("win32"),
            "t3-acp-mcp-bridge.exe"
        );
        assert_eq!(
            acp_mcp_bridge_executable_name("darwin"),
            "t3-acp-mcp-bridge"
        );
        assert_eq!(
            acp_mcp_bridge_executable_name("linux"),
            "t3-acp-mcp-bridge"
        );
    }

    #[test]
    fn test_acp_mcp_bridge_candidates_bundled() {
        let input = AcpMcpBridgeCandidateInput {
            platform: "darwin".to_string(),
            executable_path: "/Applications/Ortres.app/Contents/MacOS/ortres".to_string(),
            resources_path: Some("/Applications/Ortres.app/Contents/Resources".to_string()),
            module_directory: "/Applications/Ortres.app/Contents/Resources/app/server/dist"
                .to_string(),
        };

        let candidates = acp_mcp_bridge_candidates(&input);
        assert!(!candidates.is_empty());
        // Should contain bundled candidate
        assert!(candidates.iter().any(|c| c.contains("acp-mcp-bridge")));
    }

    #[test]
    fn test_acp_mcp_bridge_candidates_deduplication() {
        let input = AcpMcpBridgeCandidateInput {
            platform: "linux".to_string(),
            executable_path: "/usr/bin/ortres".to_string(),
            resources_path: None,
            module_directory: "/opt/ortres/packages/provider-acp/src/server".to_string(),
        };

        let candidates = acp_mcp_bridge_candidates(&input);
        // Verify no duplicates
        let mut seen = std::collections::HashSet::new();
        for candidate in &candidates {
            assert!(seen.insert(candidate), "Duplicate found: {}", candidate);
        }
    }

    #[test]
    fn test_constants() {
        assert_eq!(ACP_MCP_BRIDGE_PATH_ENV, "T3_ACP_MCP_BRIDGE_PATH");
        assert_eq!(NODE_ACP_MCP_BRIDGE, "node");
    }
}