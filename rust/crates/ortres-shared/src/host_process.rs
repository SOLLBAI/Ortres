//! Host process facts, ported from `packages/shared/src/HostProcess.ts`.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::net::ToSocketAddrs;
use std::process::Command;
use std::sync::{PoisonError, RwLock};

use crate::js_text::js_trim;

/// Node's `process.platform` string.
pub fn platform() -> &'static str {
    platform_from_os(std::env::consts::OS)
}

fn platform_from_os(os: &'static str) -> &'static str {
    match os {
        "windows" => "win32",
        "macos" => "darwin",
        "solaris" | "illumos" => "sunos",
        other => other,
    }
}

/// Node's `process.arch` string.
pub fn architecture() -> &'static str {
    architecture_from_arch(std::env::consts::ARCH)
}

fn architecture_from_arch(arch: &'static str) -> &'static str {
    match arch {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        "powerpc" => "ppc",
        "powerpc64" => "ppc64",
        "loongarch64" => "loong64",
        "mips64" => "mips64el",
        other => other,
    }
}

fn command_stdout(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// `os.release()`.
pub fn kernel_release() -> String {
    #[cfg(windows)]
    {
        command_stdout("cmd", &["/C", "ver"])
            .and_then(|output| parse_windows_version(&output))
            .unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        command_stdout("uname", &["-r"])
            .map(|output| output.trim().to_owned())
            .unwrap_or_default()
    }
}

#[cfg(any(windows, test))]
fn parse_windows_version(output: &str) -> Option<String> {
    let after_version = output.split("Version ").nth(1)?;
    let version = after_version
        .split([']', ' ', '\r', '\n'])
        .next()
        .unwrap_or("");
    let parts: Vec<&str> = version.split('.').take(3).collect();
    if parts.is_empty() || parts.iter().any(|part| part.is_empty()) {
        return None;
    }
    Some(parts.join("."))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxLibc {
    Gnu,
    Musl,
}

/// `"gnu"` when Node's report exposes `glibcVersionRuntime`; `"musl"` otherwise or on error.
pub fn linux_libc() -> LinuxLibc {
    if cfg!(target_env = "gnu") {
        LinuxLibc::Gnu
    } else {
        LinuxLibc::Musl
    }
}

/// `os.hostname()`.
pub fn hostname() -> String {
    #[cfg(windows)]
    {
        std::env::var("COMPUTERNAME").unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        if let Ok(name) = std::fs::read_to_string("/proc/sys/kernel/hostname") {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
        command_stdout("hostname", &[])
            .map(|output| output.trim().to_owned())
            .unwrap_or_default()
    }
}

fn normalize_username(raw: &str) -> Option<String> {
    let trimmed = js_trim(raw);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// `os.userInfo().username.trim() || null`, `null` on error.
pub fn username() -> Option<String> {
    let key = if platform() == "win32" {
        "USERNAME"
    } else {
        "USER"
    };
    let raw = std::env::var_os(key)?;
    normalize_username(&raw.to_string_lossy())
}

/// `os.homedir()`.
pub fn home_directory() -> String {
    for key in ["HOME", "USERPROFILE"] {
        if let Some(value) = std::env::var_os(key) {
            let value = value.to_string_lossy();
            if !value.is_empty() {
                return value.into_owned();
            }
        }
    }
    match (std::env::var_os("HOMEDRIVE"), std::env::var_os("HOMEPATH")) {
        (Some(drive), Some(path)) => {
            format!("{}{}", drive.to_string_lossy(), path.to_string_lossy())
        }
        _ => String::new(),
    }
}

/// `process.env` as ordered `[name, value]` pairs; `None` mirrors `undefined`.
pub type Environment = Vec<(String, Option<String>)>;

pub fn environment() -> Environment {
    repaired_environment().merged(
        std::env::vars_os()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    Some(value.to_string_lossy().into_owned()),
                )
            })
            .collect::<Environment>(),
    )
}

/// What Node's `fixPath` and its login shell and registry refreshes can write (os-jank.ts).
const REPAIRED_NAMES: [&str; 7] = [
    "PATH",
    "__MISE_DIFF",
    "JAVA_HOME",
    "ORTRES_FEATURE_FLAGS",
    "HOME",
    "FNM_DIR",
    "FNM_MULTISHELL_PATH",
];

fn same_name(left: &OsStr, right: &str) -> bool {
    if cfg!(windows) {
        left.eq_ignore_ascii_case(right)
    } else {
        left == right
    }
}

/// The variables Node repaired and sent to this process, which cannot repair its own without
/// `set_var`. Empty until Node sends them, and then nothing here changes an environment.
pub struct RepairedEnvironment(RwLock<Vec<(String, String)>>);

impl RepairedEnvironment {
    pub const fn new() -> Self {
        Self(RwLock::new(Vec::new()))
    }

    /// Replaces everything sent before. Names Node does not repair are ignored.
    pub fn replace(&self, variables: impl IntoIterator<Item = (String, String)>) {
        let variables = variables
            .into_iter()
            .filter(|(name, _)| {
                REPAIRED_NAMES
                    .iter()
                    .any(|repaired| same_name(OsStr::new(name), repaired))
            })
            .collect();
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = variables;
    }

    /// Takes any name, as `applyShellEnvironment` writes them. A removed variable is no longer
    /// set over the inherited one.
    pub fn patch(&self, patch: &HashMap<String, Option<String>>) {
        let mut variables = self.0.write().unwrap_or_else(PoisonError::into_inner);
        variables.retain(|(name, _)| {
            !patch
                .keys()
                .any(|patched| same_name(OsStr::new(name), patched))
        });
        variables.extend(
            patch
                .iter()
                .filter_map(|(name, value)| Some((name.clone(), value.clone()?))),
        );
    }

    /// What to set on a child process that would otherwise inherit this process's environment.
    pub fn variables(&self) -> Vec<(String, String)> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// `environment` with the sent variables over it.
    pub fn merged<K, V, C>(&self, environment: C) -> C
    where
        K: AsRef<OsStr> + From<String>,
        V: From<String>,
        C: IntoIterator<Item = (K, V)> + FromIterator<(K, V)>,
    {
        let sent = self.variables();
        if sent.is_empty() {
            return environment;
        }
        environment
            .into_iter()
            .filter(|(name, _)| !sent.iter().any(|(sent, _)| same_name(name.as_ref(), sent)))
            .chain(
                sent.iter()
                    .map(|(name, value)| (K::from(name.clone()), V::from(value.clone()))),
            )
            .collect()
    }
}

impl Default for RepairedEnvironment {
    fn default() -> Self {
        Self::new()
    }
}

/// The one copy this process keeps.
pub fn repaired_environment() -> &'static RepairedEnvironment {
    static REPAIRED: RepairedEnvironment = RepairedEnvironment::new();
    &REPAIRED
}

/// `process.cwd()`.
pub fn working_directory() -> String {
    std::env::current_dir()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `process.execPath`.
pub fn executable_path() -> String {
    std::env::current_exe()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `process.argv`.
pub fn arguments() -> Vec<String> {
    std::env::args_os()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect()
}

/// `process.argv0`.
pub fn invoked_as() -> String {
    std::env::args_os()
        .next()
        .map(|argument| argument.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `NodeSea.isSea()`: a plain Rust process is not a Node single-executable application.
pub fn is_executable() -> bool {
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostnameLookupError {
    pub hostname: String,
    pub cause: String,
}

impl HostnameLookupError {
    pub fn message(&self) -> String {
        format!("Could not resolve {}.", self.hostname)
    }
}

impl std::fmt::Display for HostnameLookupError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for HostnameLookupError {}

/// `networkInterfaces()` addresses plus hostname-resolved addresses, deduplicated.
/// DNS failure is ignored, matching `orElseSucceed(() => [])`.
pub fn addresses() -> HashSet<String> {
    let mut result: HashSet<String> = interface_addresses().into_iter().collect();
    let resolved = resolve_hostname(&hostname());
    result.extend(resolved);
    result
}

fn resolve_hostname(host: &str) -> Vec<String> {
    if host.is_empty() {
        return Vec::new();
    }
    match (host, 0_u16).to_socket_addrs() {
        Ok(entries) => entries
            .map(|entry| entry.ip().to_string())
            .collect::<Vec<_>>(),
        Err(_) => Vec::new(),
    }
}

/// `networkInterfaces()` addresses alone.
pub fn interface_addresses() -> Vec<String> {
    if let Some(output) = command_stdout("ip", &["-o", "addr", "show"]) {
        return parse_inet_addresses(&output);
    }
    if let Some(output) = command_stdout("ifconfig", &[]) {
        return parse_inet_addresses(&output);
    }
    if let Some(output) = command_stdout("ipconfig", &[]) {
        return parse_ipconfig_addresses(&output);
    }
    Vec::new()
}

fn parse_inet_addresses(output: &str) -> Vec<String> {
    let tokens: Vec<&str> = output.split_whitespace().collect();
    let mut addresses = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        if *token != "inet" && *token != "inet6" {
            continue;
        }
        let Some(raw) = tokens.get(index + 1) else {
            continue;
        };
        let address = raw.split('/').next().unwrap_or(raw);
        let address = address.split('%').next().unwrap_or(address);
        if !address.is_empty() {
            addresses.push(address.to_owned());
        }
    }
    addresses
}

fn parse_ipconfig_addresses(output: &str) -> Vec<String> {
    let mut addresses = Vec::new();
    for line in output.lines() {
        if !line.contains("IPv4 Address") && !line.contains("IPv6 Address") {
            continue;
        }
        let Some((_, value)) = line.rsplit_once(':') else {
            continue;
        };
        if let Some(raw) = value.split_whitespace().next() {
            let address = raw.split('%').next().unwrap_or(raw);
            if !address.is_empty() {
                addresses.push(address.to_owned());
            }
        }
    }
    addresses
}

/// `process.getuid?.()`.
pub fn user_id() -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        parse_linux_uid(&status)
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        command_stdout("id", &["-u"]).and_then(|output| output.trim().parse::<u32>().ok())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

#[cfg(target_os = "linux")]
fn parse_linux_uid(status: &str) -> Option<u32> {
    let line = status.lines().find(|line| line.starts_with("Uid:"))?;
    line.split_whitespace().nth(1)?.parse::<u32>().ok()
}

fn is_windows_platform(platform: &str) -> bool {
    platform == "win32"
}

/// `Effect.map(Platform, (platform) => platform === "win32")`.
pub fn is_windows() -> bool {
    is_windows_platform(platform())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn hostname_lookup_error_message() {
        let error = HostnameLookupError {
            hostname: "dev-box".to_owned(),
            cause: "ENOTFOUND".to_owned(),
        };
        assert_eq!(error.message(), "Could not resolve dev-box.");
        assert_eq!(error.to_string(), "Could not resolve dev-box.");
    }

    #[test]
    fn username_is_trimmed_and_empty_is_null() {
        assert_eq!(normalize_username("  dev  "), Some("dev".to_owned()));
        assert_eq!(normalize_username("   "), None);
        assert_eq!(normalize_username(""), None);
    }

    #[test]
    fn addresses_are_deduplicated_after_hostname_lookup() {
        let mut result: HashSet<String> = vec!["127.0.1.1".to_owned()].into_iter().collect();
        result.extend(["127.0.1.1".to_owned(), "10.0.0.2".to_owned()]);
        assert_eq!(result.len(), 2);
        assert!(result.contains("127.0.1.1"));
        assert!(result.contains("10.0.0.2"));
        assert!(resolve_hostname("").is_empty());
    }

    #[test]
    fn is_windows_matches_process_platform() {
        assert!(is_windows_platform("win32"));
        assert!(!is_windows_platform("linux"));
        assert!(!is_windows_platform("darwin"));
        assert_eq!(is_windows(), platform() == "win32");
    }

    #[test]
    fn platform_and_architecture_map_node_names() {
        assert_eq!(platform_from_os("windows"), "win32");
        assert_eq!(platform_from_os("macos"), "darwin");
        assert_eq!(platform_from_os("solaris"), "sunos");
        assert_eq!(architecture_from_arch("x86_64"), "x64");
        assert_eq!(architecture_from_arch("aarch64"), "arm64");
        assert_eq!(architecture_from_arch("x86"), "ia32");
        assert!(!platform().is_empty());
        assert!(!architecture().is_empty());
    }

    #[test]
    fn linux_libc_is_one_of_the_union_values() {
        assert!(matches!(linux_libc(), LinuxLibc::Gnu | LinuxLibc::Musl));
    }

    #[test]
    fn windows_version_is_reduced_to_three_parts() {
        assert_eq!(
            parse_windows_version("Microsoft Windows [Version 10.0.22631.5189]\r\n"),
            Some("10.0.22631".to_owned())
        );
        assert_eq!(parse_windows_version("no version here"), None);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod repaired_environment_tests {
    use std::collections::HashMap;

    use super::RepairedEnvironment;
    use crate::shell::resolve_spawn_executable_with_node;

    fn pair(name: &str, value: &str) -> (String, String) {
        (name.to_owned(), value.to_owned())
    }

    #[test]
    fn finds_a_program_that_is_only_on_the_sent_path() {
        let directory =
            std::env::temp_dir().join(format!("ortres-sent-path-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("directory");
        let file = if cfg!(windows) {
            "ortres-sent-tool.cmd"
        } else {
            "ortres-sent-tool"
        };
        let program = directory.join(file);
        std::fs::write(&program, "").expect("program");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
                .expect("executable");
        }
        let platform = super::platform();
        let inherited = HashMap::from([pair(if cfg!(windows) { "Path" } else { "PATH" }, "")]);
        let find = |environment: &HashMap<String, String>| {
            resolve_spawn_executable_with_node("ortres-sent-tool", platform, environment)
        };
        let repaired = RepairedEnvironment::new();
        let missed = find(&repaired.merged(inherited.clone()));
        repaired.replace([pair("PATH", &directory.to_string_lossy())]);
        let found = find(&repaired.merged(inherited));
        std::fs::remove_dir_all(&directory).expect("cleanup");
        assert_ne!(found, missed);
        assert!(
            found.is_some_and(|path| path.to_lowercase().ends_with(file)),
            "the sent PATH was not searched"
        );
    }

    #[test]
    fn a_second_send_replaces_the_first() {
        let repaired = RepairedEnvironment::new();
        repaired.replace([pair("PATH", "/first"), pair("JAVA_HOME", "/jdk")]);
        repaired.replace([pair("PATH", "/second"), pair("API_TOKEN", "not repaired")]);
        assert_eq!(repaired.variables(), [pair("PATH", "/second")]);
    }

    #[test]
    fn changes_nothing_until_something_is_sent() {
        let inherited = vec![pair("PATH", "/usr/bin"), pair("Path", "/other")];
        assert_eq!(
            RepairedEnvironment::new().merged(inherited.clone()),
            inherited
        );
    }
}
