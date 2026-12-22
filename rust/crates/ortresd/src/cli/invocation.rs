#![allow(dead_code)]

//! Port of `apps/server/src/cli/invocation.ts`: which `t3` command runs this install.
//!
//! The `HostProcess` services TS reads one by one are the fields of [`HostProcess`].

use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Instant;

use ortres_shared::js_text::{js_trim, js_trim_end};
use ortres_shared::shell::command_resolution_cache_max_entries::{
    CommandResolutionCache, resolve_command_path_for_platform,
};
use serde::{Deserialize, Serialize};

use crate::cloud::published_archive::{
    find_posix_launcher, read_posix_launcher_target, resolve_launcher_path,
};

/// `/^(.*)\/runtime\/versions\/[^/]+\/t3$/`: the home of a downloaded runtime's executable.
fn pinned_runtime_entry(entry: &str) -> Option<&str> {
    let (versions, version) = entry.strip_suffix("/t3")?.rsplit_once('/')?;
    let home = versions.strip_suffix("/runtime/versions")?;
    (!version.is_empty()).then_some(home)
}

/// The prefix of a global npm install's entry point.
fn npm_global_prefix(entry: &str) -> Option<&str> {
    entry
        .strip_suffix("/dist/bin.mjs")
        .or_else(|| entry.strip_suffix("/bin/t3.mjs"))?
        .strip_suffix("/lib/node_modules/t3")
}

/// Whether Homebrew, or a mise tool other than Node, manages this prefix.
fn is_managed_prefix(prefix: &str) -> bool {
    let lower = prefix.to_ascii_lowercase();
    let installs = "/mise/installs/";
    lower.contains("/cellar/")
        || lower.contains("/caskroom/")
        || prefix.match_indices(installs).any(|(at, _)| {
            prefix[at + installs.len()..]
                .split_once('/')
                .is_some_and(|(tool, _)| !tool.is_empty() && tool != "node")
        })
}

/// The host facts these helpers read. `version` is `apps/server/package.json`'s version.
#[derive(Debug, Clone)]
pub struct HostProcess {
    pub environment: HashMap<String, String>,
    pub platform: String,
    pub executable_path: String,
    pub arguments: Vec<String>,
    pub is_executable: bool,
    pub invoked_as: String,
    pub working_directory: String,
    pub home_directory: String,
    pub version: String,
}

impl HostProcess {
    fn env(&self, name: &str) -> Option<&str> {
        self.environment
            .get(name)
            .map(|value| js_trim(value))
            .filter(|value| !value.is_empty())
    }

    fn environment_entries(&self) -> Vec<(String, Option<String>)> {
        self.environment
            .iter()
            .map(|(name, value)| (name.clone(), Some(value.clone())))
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliRunner {
    Npx,
    PnpmDlx,
    Bunx,
}

impl CliRunner {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Npx => "npx",
            Self::PnpmDlx => "pnpm dlx",
            Self::Bunx => "bunx",
        }
    }
}

/// `ServerInstallation` from `packages/contracts/src/environment.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind")]
pub enum ServerInstallation {
    #[serde(rename = "npx")]
    Npx,
    #[serde(rename = "pnpm-dlx")]
    PnpmDlx,
    #[serde(rename = "bunx")]
    Bunx,
    #[serde(rename = "npm-global")]
    NpmGlobal { prefix: String },
    #[serde(rename = "t3-launcher")]
    T3Launcher {
        launcher: String,
        #[serde(rename = "baseDir")]
        base_dir: String,
    },
}

/// Detection is best-effort; callers must fail closed to a plain `t3` command.
pub fn detect_cli_runner(entry_path: &str) -> Option<CliRunner> {
    let path = entry_path.replace('\\', "/");
    let includes = |parts: &[&str]| parts.iter().any(|part| path.contains(part));
    if includes(&["/_npx/"]) {
        return Some(CliRunner::Npx);
    }
    if includes(&["/pnpm/dlx/", "/.pnpm/dlx/", "/pnpm-cache/dlx/"]) {
        return Some(CliRunner::PnpmDlx);
    }
    if includes(&["/.bun/install/cache/", "/bunx-"]) {
        return Some(CliRunner::Bunx);
    }
    None
}

#[derive(Deserialize)]
struct InstallManifestBin {
    t3: String,
}

/// An absent `bin` is allowed; a `null` one is not.
fn present<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<InstallManifestBin>, D::Error> {
    InstallManifestBin::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct InstallManifest {
    name: String,
    version: String,
    #[serde(default, deserialize_with = "present")]
    bin: Option<InstallManifestBin>,
}

fn read_install_manifest(path: &Path) -> Option<InstallManifest> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// The npm package is `ortres`; installs from before the rename are named `t3`.
const NPM_PACKAGE_NAMES: [&str; 2] = ["ortres", "t3"];

fn find_global_package_root(prefix: &str) -> Option<std::path::PathBuf> {
    NPM_PACKAGE_NAMES
        .iter()
        .map(|name| Path::new(prefix).join("lib/node_modules").join(name))
        .find(|root| root.join("package.json").exists())
}

fn parent_of(path: &str) -> &Path {
    Path::new(path)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// `ORTRES_NPM_LAUNCHER_PATH` is inherited by child shells, so accept it only for this package
/// version to avoid claiming another `t3` invocation is the npm install.
pub fn resolve_entry_path(host: &HostProcess) -> String {
    if let Some(npm_launcher) = host.env("ORTRES_NPM_LAUNCHER_PATH") {
        // `path.join` drops the `..` before the filesystem sees it.
        let directory = parent_of(npm_launcher);
        let package = directory.parent().unwrap_or(directory);
        if read_install_manifest(&package.join("package.json")).is_some_and(|manifest| {
            NPM_PACKAGE_NAMES.contains(&manifest.name.as_str()) && manifest.version == host.version
        }) {
            return npm_launcher.to_string();
        }
    }
    if host.is_executable {
        return host.executable_path.clone();
    }
    host.arguments.get(1).cloned().unwrap_or_default()
}

fn real_path(path: impl AsRef<Path>) -> Option<String> {
    let resolved = std::fs::canonicalize(path).ok()?;
    let text = resolved.to_string_lossy();
    // Node's realpath has no `\\?\` prefix.
    Some(match text.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_string(),
    })
}

/// `path.resolve`: absolute, with `.` and `..` removed without reading links.
fn resolve_path(base: &Path, path: &str) -> String {
    let mut resolved = std::path::PathBuf::new();
    for component in base.join(path).components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    resolved.to_string_lossy().into_owned()
}

fn or_root(path: &str) -> &str {
    if path.is_empty() { "/" } else { path }
}

pub fn resolve_server_installation(host: &HostProcess) -> Option<ServerInstallation> {
    let entry = real_path(resolve_entry_path(host))?;
    if let Some(runtime_home) = pinned_runtime_entry(&entry) {
        let runtime_home = or_root(runtime_home);
        let environment = host.environment_entries();
        let launched_as = resolve_launcher_path(
            &host.invoked_as,
            &host.working_directory,
            &environment,
            &host.platform,
        )?;
        let (launcher, target) = match std::fs::read_link(&launched_as) {
            Ok(link) => {
                let target = resolve_path(parent_of(&launched_as), &link.to_string_lossy());
                (launched_as, target)
            }
            Err(_) => {
                // A launcher script execs the runtime itself, so look for the script that runs it.
                // None for a runtime started directly, as SSH launches do, or through a copy.
                let versions_dir = Path::new(runtime_home).join("runtime/versions");
                let launcher = find_posix_launcher(
                    &launched_as,
                    &versions_dir.to_string_lossy(),
                    &host.working_directory,
                    &environment,
                    &host.home_directory,
                )?;
                let target = read_posix_launcher_target(&launcher)?;
                (launcher, target)
            }
        };
        // Keep the home as the launcher spells it; `t3 update` only repoints launchers into that spelling.
        let base_dir = or_root(pinned_runtime_entry(&target)?).to_string();
        if real_path(&base_dir)? != runtime_home {
            return None;
        }
        return Some(ServerInstallation::T3Launcher { launcher, base_dir });
    }
    let Some(prefix) = npm_global_prefix(&entry) else {
        return Some(match detect_cli_runner(&entry)? {
            CliRunner::Npx => ServerInstallation::Npx,
            CliRunner::PnpmDlx => ServerInstallation::PnpmDlx,
            CliRunner::Bunx => ServerInstallation::Bunx,
        });
    };
    if host.platform == "win32" {
        return None;
    }
    let prefix = or_root(prefix);
    if prefix.contains("/node_modules/") || is_managed_prefix(prefix) {
        return None;
    }

    let package_root = find_global_package_root(prefix)?;
    let manifest = read_install_manifest(&package_root.join("package.json"))?;
    if !NPM_PACKAGE_NAMES.contains(&manifest.name.as_str()) {
        return None;
    }
    let bin = real_path(resolve_path(
        &package_root,
        &format!("./{}", manifest.bin?.t3),
    ))?;
    let global_bin = real_path(Path::new(prefix).join("bin/t3"))?;
    (global_bin == bin && bin == entry).then(|| ServerInstallation::NpmGlobal {
        prefix: prefix.to_string(),
    })
}

/// The original package spec is unavailable at startup; infer its channel from the version.
fn suggested_package_spec(version: &str) -> String {
    let prerelease = version
        .find(['-', '+'])
        .filter(|at| *at > 0)
        .and_then(|at| version[at..].strip_prefix('-'));
    for channel in ["nightly", "preview"] {
        if prerelease
            .and_then(|prerelease| prerelease.strip_prefix(channel))
            .is_some_and(|rest| rest.starts_with('.'))
        {
            return format!("ortres@{channel}");
        }
    }
    "ortres".to_string()
}

fn format_cli_command(subcommand: &str, entry_path: &str, version: &str) -> String {
    match detect_cli_runner(entry_path) {
        None => format!("t3 {subcommand}"),
        Some(runner) => format!(
            "{} {} {subcommand}",
            runner.as_str(),
            suggested_package_spec(version)
        ),
    }
}

pub fn resolve_cli_command(host: &HostProcess, subcommand: &str) -> String {
    format_cli_command(subcommand, &resolve_entry_path(host), &host.version)
}

fn shell_word(value: &str) -> String {
    let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&byte);
    if !value.is_empty() && value.bytes().all(is_plain) {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', r#"'"'"'"#))
    }
}

/// PowerShell also treats typographic quotes as delimiters; escape them and suppress expansion.
fn powershell_word(value: &str) -> String {
    let mut word = String::from("\"");
    for char in value.chars() {
        match char {
            '`' | '$' => word.push('`'),
            '"' | '\u{201C}' | '\u{201D}' | '\u{201E}' => word.push(char),
            _ => {}
        }
        word.push(char);
    }
    word.push('"');
    word
}

pub fn host_shell_word(platform: &str, value: &str) -> String {
    if platform == "win32" {
        powershell_word(value)
    } else {
        shell_word(value)
    }
}

/// Script installs have no single launcher; desktop shims and standalone binaries do.
fn resolve_install_launcher(host: &HostProcess) -> Option<String> {
    if let Some(shim) = host.env("ORTRES_CLI_PATH")
        && Path::new(shim).exists()
    {
        return Some(shim.to_string());
    }
    host.is_executable.then(|| host.executable_path.clone())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCliCommand {
    pub command: String,
    pub launcher: bool,
}

/// `resolveCommandPath`, with the cache TS keeps for the whole process.
fn resolve_command_path(command: &str, host: &HostProcess) -> Option<String> {
    static CACHE: Mutex<CommandResolutionCache> = Mutex::new(Vec::new());
    static STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);
    resolve_command_path_for_platform(
        command,
        &host.platform,
        &host.environment,
        &mut CACHE.lock().unwrap_or_else(PoisonError::into_inner),
        i128::try_from(STARTED.elapsed().as_nanos()).unwrap_or(i128::MAX),
    )
}

/// Uses this install's `t3` on PATH, the originating runner, or its absolute launcher path.
/// Arguments are quoted for POSIX shells or PowerShell on Windows.
pub fn resolve_host_cli_command(
    host: &HostProcess,
    subcommand: &str,
    args: &[&str],
) -> HostCliCommand {
    let platform = host.platform.as_str();
    // An empty subcommand names the root `t3` command.
    let with_args = |prefix: &str, launcher: bool| HostCliCommand {
        command: std::iter::once(js_trim_end(prefix).to_string())
            .chain(args.iter().map(|arg| host_shell_word(platform, arg)))
            .collect::<Vec<_>>()
            .join(" "),
        launcher,
    };
    let command = resolve_cli_command(host, subcommand);
    if command != format!("t3 {subcommand}") {
        return with_args(&command, false);
    }
    if let Some(on_path) = resolve_command_path("t3", host) {
        // Windows `t3.cmd` shims are text files that never realpath to the executable they run.
        let own = match host.env("ORTRES_CLI_PATH") {
            Some(shim) => real_path(shim),
            None if platform != "win32" && host.is_executable => {
                let entry = resolve_entry_path(host);
                Some(real_path(&entry).unwrap_or(entry))
            }
            None => None,
        };
        if own.is_none() || own == real_path(&on_path) {
            let search_path = host.environment.get("PATH").map_or("", String::as_str);
            // With an empty or relative PATH entry, plain `t3` depends on the directory it runs from.
            let cwd_dependent = platform != "win32"
                && !search_path.is_empty()
                && search_path
                    .split(':')
                    .any(|entry| !Path::new(entry).is_absolute());
            if !cwd_dependent {
                return with_args(&command, false);
            }
            // The command was found from this process's own directory, whatever `host` says.
            let cwd = std::env::current_dir().unwrap_or_default();
            let quoted = host_shell_word(platform, &resolve_path(&cwd, &on_path));
            return with_args(&format!("{quoted} {subcommand}"), false);
        }
    }
    let Some(launcher) = resolve_install_launcher(host) else {
        return with_args(&command, false);
    };
    // PowerShell runs a quoted path only through the call operator.
    let quoted = host_shell_word(platform, &launcher);
    let call = if platform == "win32" {
        format!("& {quoted}")
    } else {
        quoted
    };
    with_args(&format!("{call} {subcommand}"), true)
}

/// A hint's command, run against the caller's `--base-dir` when one was given.
pub fn resolve_host_cli_hint(
    host: &HostProcess,
    subcommand: &str,
    base_dir: Option<&str>,
    args: &[&str],
) -> String {
    let base_dir = base_dir.map(|dir| ["--base-dir", dir]);
    let args: Vec<&str> = base_dir.iter().flatten().chain(args).copied().collect();
    resolve_host_cli_command(host, subcommand, &args).command
}

const ROOT_PATH_DIRECTORIES: [&str; 6] = [
    "/usr/local/sbin",
    "/usr/local/bin",
    "/usr/sbin",
    "/usr/bin",
    "/sbin",
    "/bin",
];

/// `sudo` resets PATH on most distributions, which drops a user-installed Node
/// (nvm, fnm, a tarball) and with it `npx` or a global `t3`, so the command
/// carries PATH through unless Node is on root's PATH too. An absolute launcher
/// needs neither.
pub fn resolve_root_cli_command(host: &HostProcess, subcommand: &str, args: &[&str]) -> String {
    let HostCliCommand { command, launcher } = resolve_host_cli_command(host, subcommand, args);
    let system_node = ROOT_PATH_DIRECTORIES
        .iter()
        .any(|directory| host.executable_path.starts_with(&format!("{directory}/")));
    if launcher || system_node {
        format!("sudo {command}")
    } else {
        format!("sudo env \"PATH=$PATH\" {command}")
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    const VERSION: &str = "9.8.7";

    fn host(node: &str, entry: &str) -> HostProcess {
        HostProcess {
            environment: HashMap::from([("PATH".to_string(), String::new())]),
            platform: "linux".to_string(),
            executable_path: node.to_string(),
            arguments: vec![node.to_string(), entry.to_string()],
            is_executable: false,
            invoked_as: String::new(),
            working_directory: std::env::temp_dir().to_string_lossy().into_owned(),
            home_directory: String::new(),
            version: VERSION.to_string(),
        }
    }

    fn write(path: &Path, contents: &str) -> String {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn detects_the_runner_from_the_entry_path() {
        for (entry, runner) in [
            (r"C:\npm\_npx\1\node_modules\t3\dist\bin.mjs", Some("npx")),
            ("/c/pnpm-cache/dlx/1/bin.mjs", Some("pnpm dlx")),
            ("/tmp/bunx-501-t3/bin.mjs", Some("bunx")),
            ("/opt/t3/bin.mjs", None),
        ] {
            assert_eq!(detect_cli_runner(entry).map(CliRunner::as_str), runner);
        }
        assert_eq!(suggested_package_spec("1.2.3"), "ortres");
        assert_eq!(suggested_package_spec("1.2.3-nightly.4"), "ortres@nightly");
        assert_eq!(suggested_package_spec("1.2.3-beta.4"), "ortres");
    }

    // TS: "keeps a user-installed Node reachable when the command runs under sudo" (npx cases)
    #[test]
    fn keeps_a_user_installed_node_reachable_under_sudo() {
        let npx = "/home/theo/.npm/_npx/abc/node_modules/t3/dist/bin.mjs";
        let root = |node: &str| resolve_root_cli_command(&host(node, npx), "browser setup", &[]);
        assert_eq!(root("/usr/bin/node"), "sudo npx ortres browser setup");
        assert_eq!(
            root("/home/theo/.nvm/versions/node/v24/bin/node"),
            r#"sudo env "PATH=$PATH" npx ortres browser setup"#
        );
    }

    // TS: "keeps the arguments, so root runs setup on the same T3 home"
    #[test]
    fn keeps_the_arguments() {
        let mut standalone = host("/opt/t3/t3", "/opt/t3/t3");
        standalone.is_executable = true;
        assert_eq!(
            resolve_root_cli_command(
                &standalone,
                "browser setup",
                &["--base-dir", "/srv/t3 home"]
            ),
            "sudo /opt/t3/t3 browser setup --base-dir '/srv/t3 home'"
        );
        assert_eq!(
            resolve_host_cli_hint(&standalone, "", Some("/srv"), &["--x"]),
            "/opt/t3/t3 --base-dir /srv --x"
        );
    }

    // TS: "renders a PowerShell command line on Windows"
    #[test]
    fn renders_a_power_shell_command_line_on_windows() {
        let home = tempfile::tempdir().unwrap();
        let shim = write(&home.path().join("t3.cmd"), "@echo off\r\n");
        let command = |platform: &str, shim: Option<&str>, base_dir: &str| {
            let mut host = host(
                "C:\\Program Files\\Ortres\\t3.exe",
                "C:\\Program Files\\Ortres\\resources\\app.asar\\apps\\server\\dist\\bin.mjs",
            );
            host.platform = platform.to_string();
            if let Some(shim) = shim {
                host.environment
                    .insert("ORTRES_CLI_PATH".to_string(), shim.to_string());
            }
            resolve_host_cli_command(&host, "doctor", &["--base-dir", base_dir]).command
        };
        let base_dir = "C:\\Users\\Jane Doe\\.t3";
        assert_eq!(
            command("win32", Some(&shim), base_dir),
            format!("& \"{shim}\" doctor \"--base-dir\" \"{base_dir}\"")
        );
        assert_eq!(
            command("win32", None, base_dir),
            format!("t3 doctor \"--base-dir\" \"{base_dir}\"")
        );
        assert_eq!(
            command("win32", None, "C:\\T3\\\u{201C}Archive\u{201D}"),
            "t3 doctor \"--base-dir\" \"C:\\T3\\\u{201C}\u{201C}Archive\u{201D}\u{201D}\""
        );
        assert!(
            command("linux", Some(&shim), base_dir)
                .ends_with(" doctor --base-dir 'C:\\Users\\Jane Doe\\.t3'")
        );
    }

    #[test]
    fn package_managers_own_their_prefixes() {
        for (prefix, managed) in [
            ("/opt/homebrew/Cellar/node/24", true),
            ("/opt/homebrew/caskroom/x/1", true),
            ("/home/theo/.local/share/mise/installs/npm-t3/1.0", true),
            ("/home/theo/.local/share/mise/installs/node/24.0.0", false),
            ("/usr/local", false),
        ] {
            assert_eq!(is_managed_prefix(prefix), managed, "{prefix}");
        }
        assert_eq!(pinned_runtime_entry("/runtime/versions/1/t3"), Some(""));
        assert_eq!(pinned_runtime_entry("/h/runtime/versions//t3"), None);
        assert_eq!(pinned_runtime_entry("/h/runtime/1.0.0/t3"), None);
    }

    #[test]
    fn words_are_quoted_for_each_shell() {
        assert_eq!(host_shell_word("linux", "it's"), r#"'it'"'"'s'"#);
        assert_eq!(host_shell_word("linux", ""), "''");
        assert_eq!(host_shell_word("win32", "`$\""), "\"```$\"\"\"");
    }

    fn manifest(name: &str, version: &str, bin: &str) -> String {
        serde_json::json!({ "name": name, "version": version, "bin": { "t3": bin } }).to_string()
    }

    // TS: "recognizes runner caches for script packages and the npm launcher"
    #[test]
    fn recognizes_runner_caches_for_script_packages_and_the_npm_launcher() {
        let root = tempfile::tempdir().unwrap();
        let executable = write(&root.path().join(".t3/runtime/versions/1.0.0/t3"), "");
        for (relative, expected) in [
            (
                "npm/_npx/hash/node_modules/t3/dist/bin.mjs",
                ServerInstallation::Npx,
            ),
            (
                "npm/_npx/hash/node_modules/t3/bin/t3.mjs",
                ServerInstallation::Npx,
            ),
            (
                "pnpm/dlx/hash/node_modules/t3/dist/bin.mjs",
                ServerInstallation::PnpmDlx,
            ),
            (
                ".bun/install/cache/t3/dist/bin.mjs",
                ServerInstallation::Bunx,
            ),
        ] {
            let entry_path = root.path().join(relative);
            let entry = write(&entry_path, "");
            write(
                &entry_path
                    .parent()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .join("package.json"),
                &manifest("t3", VERSION, "./bin/t3.mjs"),
            );
            let mut host = host(&executable, &entry);
            if entry.ends_with("t3.mjs") {
                host.is_executable = true;
                host.environment
                    .insert("ORTRES_NPM_LAUNCHER_PATH".to_string(), entry);
            }
            assert_eq!(resolve_server_installation(&host), Some(expected));
        }
    }

    // TS: "leaves local, standalone, missing and unreadable installs unknown"
    #[test]
    fn leaves_local_standalone_missing_and_unreadable_installs_unknown() {
        let root = tempfile::tempdir().unwrap();
        for relative in [
            "project/node_modules/t3/dist/bin.mjs",
            "project/apps/server/dist/bin.mjs",
            ".t3/runtime/0.0.45/t3",
            "missing/dist/bin.mjs",
        ] {
            let path = root.path().join(relative);
            if !relative.starts_with("missing") {
                write(&path, "");
            }
            assert_eq!(
                resolve_server_installation(&host("node", &path.to_string_lossy())),
                None
            );
        }
    }

    // These need symlinks and `:`-separated PATHs, which Windows does not have.
    #[cfg(unix)]
    mod posix {
        use std::os::unix::fs::symlink;

        use super::*;
        use crate::cloud::published_archive::posix_launcher_script;

        struct Bin(tempfile::TempDir);
        impl Bin {
            fn new() -> Self {
                let dir = tempfile::tempdir().unwrap();
                write(&dir.path().join("t3"), "#!/bin/sh\n");
                Self(dir)
            }
            fn path(&self) -> String {
                self.0.path().to_string_lossy().into_owned()
            }
        }

        fn with_env(mut host: HostProcess, env: &[(&str, &str)]) -> HostProcess {
            for (name, value) in env {
                host.environment
                    .insert((*name).to_string(), (*value).to_string());
            }
            host
        }

        fn standalone(path: &str) -> HostProcess {
            let mut host = host(path, path);
            host.is_executable = true;
            host
        }

        #[test]
        fn a_global_t3_on_path_carries_path_and_arguments_through_sudo() {
            let bin = Bin::new();
            let host = with_env(
                host(
                    "/home/theo/.local/node/bin/node",
                    "/home/theo/.local/lib/node_modules/t3/dist/bin.mjs",
                ),
                &[("PATH", &bin.path())],
            );
            assert_eq!(
                resolve_root_cli_command(&host, "browser setup", &[]),
                r#"sudo env "PATH=$PATH" t3 browser setup"#
            );
            assert_eq!(
                resolve_root_cli_command(&host, "browser setup", &["--base-dir", "/srv/t3 home"]),
                r#"sudo env "PATH=$PATH" t3 browser setup --base-dir '/srv/t3 home'"#
            );
        }

        // TS: "names this install's launcher when t3 is not on PATH"
        #[test]
        fn names_this_installs_launcher_when_t3_is_not_on_path() {
            let home = tempfile::tempdir().unwrap();
            let shim = write(&home.path().join(".local bin/t3"), "#!/bin/sh\n");
            let desktop = |env: &[(&str, &str)]| {
                let host = host(
                    "/tmp/.mount_T3abc/t3code",
                    "/tmp/.mount_T3abc/resources/app.asar/apps/server/dist/bin.mjs",
                );
                let host = with_env(with_env(host, &[("ORTRES_CLI_PATH", &shim)]), env);
                resolve_root_cli_command(&host, "browser setup", &[])
            };
            let plain = r#"sudo env "PATH=$PATH" t3 browser setup"#;
            assert_eq!(desktop(&[]), format!("sudo '{shim}' browser setup"));

            // An unrelated `t3` on PATH, such as an older npm global, is another install's CLI.
            let bin = Bin::new();
            assert_eq!(
                desktop(&[("PATH", &bin.path())]),
                format!("sudo '{shim}' browser setup")
            );

            // The link the app installs onto PATH leads to its own launcher, so plain `t3` is right.
            let linked = tempfile::tempdir().unwrap();
            symlink(&shim, linked.path().join("t3")).unwrap();
            assert_eq!(
                desktop(&[("PATH", &linked.path().to_string_lossy())]),
                plain
            );

            assert_eq!(
                resolve_root_cli_command(&standalone("/opt/t3/t3"), "browser setup", &[]),
                "sudo /opt/t3/t3 browser setup"
            );
            // A standalone executable started directly (systemd, no launcher) is still this install.
            assert_eq!(
                resolve_root_cli_command(
                    &with_env(standalone("/opt/t3/t3"), &[("PATH", &bin.path())]),
                    "browser setup",
                    &[]
                ),
                "sudo /opt/t3/t3 browser setup"
            );

            // A global npm launcher runs the downloaded executable; PATH's `t3` is that launcher.
            let prefix = home.path().join("npm");
            let launcher = write(&prefix.join("lib/node_modules/t3/bin/t3.mjs"), "");
            std::fs::create_dir(prefix.join("bin")).unwrap();
            write(
                &prefix.join("lib/node_modules/t3/package.json"),
                &format!(r#"{{"name":"t3","version":"{VERSION}"}}"#),
            );
            symlink(&launcher, prefix.join("bin/t3")).unwrap();
            assert_eq!(
                resolve_root_cli_command(
                    &with_env(
                        standalone("/home/theo/.t3/runtime/versions/1.0.0/t3"),
                        &[
                            ("PATH", &prefix.join("bin").to_string_lossy()),
                            ("ORTRES_NPM_LAUNCHER_PATH", &launcher),
                        ],
                    ),
                    "browser setup",
                    &[]
                ),
                plain
            );
            assert_eq!(
                desktop(&[(
                    "ORTRES_CLI_PATH",
                    &home.path().join("gone").to_string_lossy()
                )]),
                plain
            );
        }

        // TS: "names the absolute path of a t3 found through a relative PATH entry"
        #[test]
        fn names_the_absolute_path_of_a_t3_found_through_a_relative_path_entry() {
            let bin = Bin::new();
            let command = |search_path: &str| {
                let host = with_env(
                    host("/usr/bin/node", "/opt/t3/lib/node_modules/t3/dist/bin.mjs"),
                    &[("PATH", search_path)],
                );
                resolve_host_cli_command(&host, "doctor", &[])
            };
            let absolute = HostCliCommand {
                command: format!(
                    "{} doctor",
                    host_shell_word("linux", &format!("{}/t3", bin.path()))
                ),
                launcher: false,
            };
            let cwd = std::env::current_dir().unwrap();
            let up = "../".repeat(cwd.components().count() - 1);
            // A relative entry was searched from this process's directory, unlike the user's shell.
            assert_eq!(
                command(&format!("{up}{}", bin.path().trim_start_matches('/'))),
                absolute
            );
            // An empty entry makes the shell search its own directory first, wherever that is.
            assert_eq!(command(&format!(":{}", bin.path())), absolute);
            assert_eq!(
                command(&bin.path()),
                HostCliCommand {
                    command: "t3 doctor".to_string(),
                    launcher: false
                }
            );
        }

        // TS: "requires the npm prefix's bin to point to the running package"
        #[test]
        fn requires_the_npm_prefixs_bin_to_point_to_the_running_package() {
            let root = tempfile::tempdir().unwrap();
            let prefix = root.path().canonicalize().unwrap().join("bunx-tools");
            let entry = write(&prefix.join("lib/node_modules/t3/dist/bin.mjs"), "");
            write(
                &prefix.join("lib/node_modules/t3/package.json"),
                &manifest("t3", "0.0.45", "./dist/bin.mjs"),
            );
            let global_bin = prefix.join("bin/t3");
            std::fs::create_dir(prefix.join("bin")).unwrap();
            let mut host = host("node", &entry);
            assert_eq!(resolve_server_installation(&host), None);
            symlink(&entry, &global_bin).unwrap();
            assert_eq!(
                resolve_server_installation(&host),
                Some(ServerInstallation::NpmGlobal {
                    prefix: prefix.to_string_lossy().into_owned()
                })
            );
            std::fs::remove_file(&global_bin).unwrap();
            write(&global_bin, "an unrelated t3 command");
            assert_eq!(resolve_server_installation(&host), None);
            host.platform = "win32".to_string();
            assert_eq!(resolve_server_installation(&host), None);
        }

        // TS: "proves the downloaded executable was started by a global npm launcher"
        #[test]
        fn proves_the_downloaded_executable_was_started_by_a_global_npm_launcher() {
            let root = tempfile::tempdir().unwrap();
            let prefix = root.path().canonicalize().unwrap().join("bunx-tools");
            let package = prefix.join("lib/node_modules/t3");
            let launcher = write(&package.join("bin/t3.mjs"), "");
            let executable = write(&root.path().join(".t3/runtime/versions/1.0.0/t3"), "");
            std::fs::create_dir(prefix.join("bin")).unwrap();
            symlink(&launcher, prefix.join("bin/t3")).unwrap();
            let mut host = with_env(
                standalone(&executable),
                &[("ORTRES_NPM_LAUNCHER_PATH", &launcher)],
            );
            host.invoked_as = executable;
            for (version, expected) in [
                ("0.0.1", None),
                (
                    VERSION,
                    Some(ServerInstallation::NpmGlobal {
                        prefix: prefix.to_string_lossy().into_owned(),
                    }),
                ),
            ] {
                write(
                    &package.join("package.json"),
                    &manifest("t3", version, "./bin/t3.mjs"),
                );
                assert_eq!(resolve_server_installation(&host), expected);
            }
        }

        // TS: "names the launcher that started a downloaded runtime"
        #[test]
        fn names_the_launcher_that_started_a_downloaded_runtime() {
            use std::os::unix::fs::PermissionsExt;

            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            // The install script's launcher names ~/.t3, which here links to a home elsewhere.
            let executable = write(&root.join("data/t3/runtime/versions/1.0.0/t3"), "");
            let copy = write(&root.join("bin/t3-copy"), "");
            let launcher = root.join("bin/t3").to_string_lossy().into_owned();
            symlink(root.join("data/t3"), root.join(".t3")).unwrap();
            symlink(root.join(".t3/runtime/versions/1.0.0/t3"), &launcher).unwrap();
            // Earlier PATH entries hold a directory and a non-executable file named t3.
            std::fs::create_dir_all(root.join("shadow-dir/t3")).unwrap();
            let shadow = write(&root.join("shadow-file/t3"), "");
            std::fs::set_permissions(shadow, std::fs::Permissions::from_mode(0o644)).unwrap();
            let resolve = |invoked_as: &str, path: &str| {
                let mut host = with_env(standalone(&executable), &[("PATH", path)]);
                host.invoked_as = invoked_as.to_string();
                host.working_directory = root.to_string_lossy().into_owned();
                host.home_directory = root.to_string_lossy().into_owned();
                resolve_server_installation(&host)
            };
            let path = "shadow-dir:shadow-file:bin";
            let expected = Some(ServerInstallation::T3Launcher {
                launcher: launcher.clone(),
                base_dir: root.join(".t3").to_string_lossy().into_owned(),
            });
            assert_eq!(resolve("t3", path), expected);
            assert_eq!(resolve(&launcher, path), expected);
            assert_eq!(resolve(&executable, path), None);
            assert_eq!(resolve(&copy, path), None);

            // The script launcher execs the runtime by absolute path, so argv0 names the runtime.
            std::fs::remove_file(&launcher).unwrap();
            write(
                Path::new(&launcher),
                &posix_launcher_script(
                    &root.join(".t3/runtime/versions/1.0.0/t3").to_string_lossy(),
                ),
            );
            assert_eq!(
                resolve(&executable, &root.join("bin").to_string_lossy()),
                expected
            );
        }
    }
}
