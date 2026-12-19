#![allow(dead_code)]

//! ACP MCP transport preference, ported from
//! `packages/provider-acp-registry/src/server/mcpTransport.ts`.

/// `COMMAND_CODE_EXECUTABLES` (the TypeScript regex, kept for reference).
pub const COMMAND_CODE_EXECUTABLES: &str = r"^(?:cmdc|command-code|commandcode)(?:\.exe)?$";
/// `COMMAND_CODE_ENTRY_POINTS` (the TypeScript regexes, kept for reference).
pub const COMMAND_CODE_ENTRY_POINTS: [&str; 2] = [
    r"(?:^|[\\/])node_modules[\\/]command-code[\\/]",
    r"(?:^|[\\/])command-code[\\/]dist[\\/](?:index|cli)\.mjs$",
];

/// The `AcpRegistrySettings` fields this helper reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpRegistrySettings {
    pub source: String,
    pub agent_id: String,
    pub command_path: String,
    pub command_args: Vec<String>,
}

fn is_separator(byte: u8) -> bool {
    byte == b'\\' || byte == b'/'
}

fn matches_command_code_executable(executable: &str) -> bool {
    let lower = executable.to_ascii_lowercase();
    ["cmdc", "command-code", "commandcode"]
        .iter()
        .any(|name| lower == *name || lower == format!("{name}.exe"))
}

fn matches_node_modules_entry(argument: &str) -> bool {
    let lower = argument.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let directory = b"node_modules";
    let package = b"command-code";
    for start in 0..bytes.len() {
        if start > 0 && !is_separator(bytes[start - 1]) {
            continue;
        }
        if !bytes[start..].starts_with(directory) {
            continue;
        }
        let separator = start + directory.len();
        if !bytes.get(separator).is_some_and(|byte| is_separator(*byte)) {
            continue;
        }
        let package_start = separator + 1;
        let package_end = package_start + package.len();
        if bytes.get(package_start..package_end) != Some(&package[..]) {
            continue;
        }
        if bytes
            .get(package_end)
            .is_some_and(|byte| is_separator(*byte))
        {
            return true;
        }
    }
    false
}

fn matches_command_code_dist_entry(argument: &str) -> bool {
    let lower = argument.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let suffix = b".mjs";
    let package = b"command-code";
    let dist = b"dist";
    if !bytes.ends_with(suffix) {
        return false;
    }
    let suffix_start = bytes.len() - suffix.len();
    for start in 0..suffix_start {
        if start > 0 && !is_separator(bytes[start - 1]) {
            continue;
        }
        if !bytes[start..].starts_with(package) {
            continue;
        }
        let separator = start + package.len();
        if !bytes.get(separator).is_some_and(|byte| is_separator(*byte)) {
            continue;
        }
        let dist_start = separator + 1;
        let dist_end = dist_start + dist.len();
        if bytes.get(dist_start..dist_end) != Some(&dist[..]) {
            continue;
        }
        if !bytes.get(dist_end).is_some_and(|byte| is_separator(*byte)) {
            continue;
        }
        let file_start = dist_end + 1;
        let file = bytes.get(file_start..suffix_start);
        if file == Some(b"index".as_slice()) || file == Some(b"cli".as_slice()) {
            return true;
        }
    }
    false
}

/// `prefersHttpMcpTransport`.
pub fn prefers_http_mcp_transport(settings: &AcpRegistrySettings) -> bool {
    if settings.source == "m3-native" {
        return true;
    }
    if settings.source != "local" {
        return false;
    }
    let executable = settings
        .command_path
        .split(['\\', '/'])
        .next_back()
        .unwrap_or("");
    matches_command_code_executable(executable)
        || settings.command_args.iter().any(|argument| {
            matches_node_modules_entry(argument) || matches_command_code_dist_entry(argument)
        })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn local(command_path: &str, command_args: &[&str]) -> AcpRegistrySettings {
        AcpRegistrySettings {
            source: "local".to_string(),
            agent_id: String::new(),
            command_path: command_path.to_string(),
            command_args: command_args
                .iter()
                .map(|argument| (*argument).to_string())
                .collect(),
        }
    }

    #[test]
    fn uses_http_for_the_vendored_command_code_launcher() {
        assert!(prefers_http_mcp_transport(&local(
            "C:\\Users\\me\\.t3\\bin\\cmdcode\\node.exe",
            &[
                "C:\\Users\\me\\.t3\\bin\\cmdcode\\node_modules\\command-code\\dist\\index.mjs",
                "acp",
            ],
        )));
        assert!(prefers_http_mcp_transport(&local(
            "C:\\tools\\node.exe",
            &["C:\\src\\command-code\\dist\\cli.mjs", "acp"],
        )));
    }

    #[test]
    fn uses_http_for_the_global_command_code_executable() {
        assert!(prefers_http_mcp_transport(&local(
            "C:\\tools\\cmdc.exe",
            &["acp"]
        )));
        assert!(prefers_http_mcp_transport(&local(
            "/usr/local/bin/cmdc",
            &[]
        )));
    }

    #[test]
    fn keeps_the_stdio_bridge_for_a_batch_shim_t3_refuses_to_launch() {
        assert!(!prefers_http_mcp_transport(&local(
            "C:\\tools\\cmdc.cmd",
            &["acp"]
        )));
    }

    #[test]
    fn keeps_the_stdio_bridge_for_other_local_agents() {
        assert!(!prefers_http_mcp_transport(&local(
            "C:\\tools\\node.exe",
            &["C:\\tools\\some-other-agent\\dist\\index.mjs", "acp"],
        )));
        assert!(!prefers_http_mcp_transport(&local(
            "C:\\tools\\claude-agent-acp.exe",
            &[]
        )));
        assert!(!prefers_http_mcp_transport(&local(
            "C:\\tools\\command-code\\runner.mjs",
            &[]
        )));
    }

    #[test]
    fn keeps_the_stdio_bridge_for_registry_agents() {
        let registry = AcpRegistrySettings {
            source: "registry".to_string(),
            agent_id: "claude-acp".to_string(),
            command_path: String::new(),
            command_args: Vec::new(),
        };
        assert!(!prefers_http_mcp_transport(&registry));
    }
}
