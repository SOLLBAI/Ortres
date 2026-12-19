#![allow(dead_code)]
//! The bundled Rust ACP agent host (`m3-native`), ported from
//! `packages/provider-acp-registry/src/server/m3NativeAcp.ts`.
//!
//! NOT DONE: the TS test case `decodes as a local-style source that takes HTTP MCP servers`
//! exercises `AcpRegistrySettings`, `isLocalAcpSource` (`settings.ts`) and
//! `prefersHttpMcpTransport` (`mcpTransport.ts`), which are outside this module's scope.

/// `M3_NATIVE_AGENT_ID`.
pub const M3_NATIVE_AGENT_ID: &str = "m3-native";

/// `M3_NATIVE_SUPPORTS_MULTIPLE_SESSIONS`: the host runs many `session/new` sessions on one
/// connection (it advertises `_meta.m3.multiSession`).
pub const M3_NATIVE_SUPPORTS_MULTIPLE_SESSIONS: bool = true;

/// `M3_AGENT_HOST_PATH_ENV`: environment variable that points at a specific
/// `m3-agent-host` executable.
pub const M3_AGENT_HOST_PATH_ENV: &str = "M3_AGENT_HOST_PATH";

/// `m3AgentHostExecutableName`.
pub fn m3_agent_host_executable_name(platform: &str) -> &'static str {
    if platform == "win32" {
        "m3-agent-host.exe"
    } else {
        "m3-agent-host"
    }
}

fn m3_agent_host_rust_target(platform: &str, architecture: &str) -> Option<String> {
    let arch = match architecture {
        "arm64" => "aarch64",
        "x64" => "x86_64",
        _ => return None,
    };
    match platform {
        "darwin" => Some(format!("{arch}-apple-darwin")),
        "linux" => Some(format!("{arch}-unknown-linux-gnu")),
        "win32" => Some(format!("{arch}-pc-windows-msvc")),
        _ => None,
    }
}

/// `M3AgentHostCandidateInput` (`path` is the `windows` flavour of Node's `path` module).
pub struct M3AgentHostCandidateInput<'a> {
    pub command_path: &'a str,
    pub resources_path: Option<&'a str>,
    pub module_directory: &'a str,
    pub platform: &'a str,
    pub architecture: &'a str,
    pub environment: &'a [(String, String)],
}

fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_whitespace)
}

struct Segments {
    drive: Option<String>,
    rooted: bool,
    stack: Vec<String>,
}

impl Segments {
    fn new() -> Self {
        Segments {
            drive: None,
            rooted: false,
            stack: Vec::new(),
        }
    }

    fn push_part(&mut self, part: &str, windows: bool) {
        let mut rest = part;
        if windows {
            let bytes = part.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                self.drive = Some(part[..2].to_string());
                self.rooted = bytes.get(2).is_some_and(|b| *b == b'\\' || *b == b'/');
                rest = &part[2..];
            } else if part.starts_with(['\\', '/']) {
                self.rooted = true;
            }
        } else if part.starts_with('/') {
            self.rooted = true;
        }
        for segment in rest.split(|c: char| {
            if windows {
                c == '\\' || c == '/'
            } else {
                c == '/'
            }
        }) {
            match segment {
                "" | "." => {}
                ".." => {
                    if self.stack.last().is_some_and(|last| last != "..") {
                        self.stack.pop();
                    } else if !self.rooted {
                        self.stack.push("..".to_string());
                    }
                }
                segment => self.stack.push(segment.to_string()),
            }
        }
    }

    fn render(&self, windows: bool) -> String {
        let separator = if windows { "\\" } else { "/" };
        let mut out = String::new();
        if let Some(drive) = &self.drive {
            out.push_str(drive);
        }
        if self.rooted {
            out.push_str(separator);
        }
        out.push_str(&self.stack.join(separator));
        if out.is_empty() {
            return ".".to_string();
        }
        out
    }
}

/// Node `path.join` for the `windows` flavour.
fn path_join(parts: &[&str], windows: bool) -> String {
    let mut segments = Segments::new();
    for part in parts {
        segments.push_part(part, windows);
    }
    segments.render(windows)
}

/// Node `path.resolve(base, ...parts)`: later absolute parts restart the resolution.
fn path_resolve(base: &str, parts: &[&str], windows: bool) -> String {
    let mut segments = Segments::new();
    segments.push_part(base, windows);
    for part in parts {
        let absolute = if windows {
            let bytes = part.as_bytes();
            (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
                || part.starts_with(['\\', '/'])
        } else {
            part.starts_with('/')
        };
        if absolute {
            let drive = if windows {
                segments.drive.clone()
            } else {
                None
            };
            segments = Segments::new();
            segments.drive = drive;
        }
        segments.push_part(part, windows);
    }
    segments.render(windows)
}

/// Candidate executables, most specific first.
pub fn m3_agent_host_candidates(input: &M3AgentHostCandidateInput<'_>) -> Vec<String> {
    let windows = input.platform == "win32";
    let executable = m3_agent_host_executable_name(input.platform);
    let env_override = input
        .environment
        .iter()
        .find(|(key, _)| key == M3_AGENT_HOST_PATH_ENV)
        .map(|(_, value)| value.as_str());
    let overrides: Vec<String> = [
        js_trim(input.command_path),
        js_trim(env_override.unwrap_or("")),
    ]
    .into_iter()
    .filter(|candidate| !candidate.is_empty())
    .map(str::to_string)
    .collect();
    let mut bundled: Vec<String> = Vec::new();
    if let Some(resources_path) = input.resources_path {
        bundled.push(path_join(
            &[resources_path, "agent-host", executable],
            windows,
        ));
    }
    // Packaged server: resources/app.asar/apps/server/dist -> resources/agent-host.
    bundled.push(path_resolve(
        input.module_directory,
        &["../../../../agent-host", executable],
        windows,
    ));
    bundled.push(path_resolve(
        input.module_directory,
        &["agent-host", executable],
        windows,
    ));
    let rust_target = m3_agent_host_rust_target(input.platform, input.architecture);
    let mut cargo_directories: Vec<String> = Vec::new();
    if let Some(rust_target) = &rust_target {
        cargo_directories.push(path_join(&["target", rust_target, "release"], windows));
    }
    cargo_directories.push(path_join(&["target", "release"], windows));
    cargo_directories.push(path_join(&["target", "debug"], windows));
    // packages/provider-acp-registry/src/server and apps/server/dist both sit below the repo root.
    let mut development: Vec<String> = Vec::new();
    for relative in [
        "../../../../native/agent-host",
        "../../../native/agent-host",
    ] {
        let crate_root = path_resolve(input.module_directory, &[relative], windows);
        for directory in &cargo_directories {
            development.push(path_join(&[&crate_root, directory, executable], windows));
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut candidates: Vec<String> = Vec::new();
    for candidate in overrides.into_iter().chain(bundled).chain(development) {
        if seen.insert(candidate.clone()) {
            candidates.push(candidate);
        }
    }
    candidates
}

/// `currentResourcesPath`: Electron's `process.resourcesPath`, supplied by the host that launches
/// the agent (ortresd does not run inside Electron, so it must pass the packaged resources
/// directory). Mirrors the TS check for a non-empty string.
pub fn current_resources_path(process_resources_path: Option<&str>) -> Option<String> {
    process_resources_path
        .filter(|path| !path.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn input<'a>(
        platform: &'a str,
        architecture: &'a str,
        environment: &'a [(String, String)],
        command_path: &'a str,
        resources_path: Option<&'a str>,
        module_directory: &'a str,
    ) -> M3AgentHostCandidateInput<'a> {
        M3AgentHostCandidateInput {
            command_path,
            resources_path,
            module_directory,
            platform,
            architecture,
            environment,
        }
    }

    // TS: names the executable per platform.
    #[test]
    fn names_the_executable_per_platform() {
        assert_eq!(m3_agent_host_executable_name("win32"), "m3-agent-host.exe");
        assert_eq!(m3_agent_host_executable_name("linux"), "m3-agent-host");
        assert_eq!(m3_agent_host_executable_name("darwin"), "m3-agent-host");
    }

    // TS: prefers overrides, then packaged resources, then Cargo output.
    #[test]
    fn prefers_overrides_then_packaged_resources_then_cargo_output() {
        let environment = vec![(
            M3_AGENT_HOST_PATH_ENV.to_string(),
            "/opt/m3/m3-agent-host".to_string(),
        )];
        let candidates = m3_agent_host_candidates(&input(
            "linux",
            "x64",
            &environment,
            "  /custom/host  ",
            Some("/app/resources"),
            "/repo/packages/provider-acp-registry/src/server",
        ));
        assert_eq!(
            candidates[..3],
            [
                "/custom/host",
                "/opt/m3/m3-agent-host",
                "/app/resources/agent-host/m3-agent-host",
            ]
        );
        assert!(
            candidates.contains(
                &"/repo/native/agent-host/target/x86_64-unknown-linux-gnu/release/m3-agent-host"
                    .to_string()
            )
        );
        assert!(
            candidates.contains(&"/repo/native/agent-host/target/debug/m3-agent-host".to_string())
        );
        assert_eq!(
            candidates
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            candidates.len()
        );
    }

    // TS: resolves the packaged server layout to resources/agent-host.
    #[test]
    fn resolves_the_packaged_server_layout() {
        let candidates = m3_agent_host_candidates(&input(
            "win32",
            "x64",
            &[],
            "",
            None,
            "C:\\M3\\resources\\app.asar\\apps\\server\\dist",
        ));
        assert_eq!(
            candidates[0],
            "C:\\M3\\resources\\agent-host\\m3-agent-host.exe"
        );
    }

    #[test]
    fn rust_target_and_blank_overrides_follow_the_branches() {
        assert_eq!(
            m3_agent_host_rust_target("darwin", "arm64").as_deref(),
            Some("aarch64-apple-darwin")
        );
        assert_eq!(m3_agent_host_rust_target("linux", "ia32"), None);
        assert_eq!(m3_agent_host_rust_target("freebsd", "x64"), None);

        let candidates = m3_agent_host_candidates(&input(
            "darwin",
            "arm64",
            &[(M3_AGENT_HOST_PATH_ENV.to_string(), "  ".to_string())],
            " ",
            None,
            "/repo/packages/provider-acp-registry/src/server",
        ));
        assert!(
            candidates
                .iter()
                .any(|c| c.contains("aarch64-apple-darwin/release/m3-agent-host"))
        );
        assert!(
            candidates
                .iter()
                .all(|c| !c.contains("aarch64-apple-darwin/debug"))
        );
        assert_eq!(current_resources_path(None), None);
        assert_eq!(current_resources_path(Some("")), None);
        assert_eq!(
            current_resources_path(Some("/app/resources")).as_deref(),
            Some("/app/resources")
        );
        assert_eq!(
            current_resources_path(Some("  ")).as_deref(),
            Some("  "),
            "only the empty string is absent, matching the TS length check"
        );
        let agent_id = M3_NATIVE_AGENT_ID;
        let multi = M3_NATIVE_SUPPORTS_MULTIPLE_SESSIONS;
        let env_name = M3_AGENT_HOST_PATH_ENV;
        assert_eq!(agent_id, "m3-native");
        assert!(multi);
        assert_eq!(env_name, "M3_AGENT_HOST_PATH");
    }
}
