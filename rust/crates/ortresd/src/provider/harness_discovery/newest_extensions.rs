#![allow(dead_code)]

//! Port of `apps/server/src/provider/HarnessDiscovery.ts` lines 323–648 (part 2 of 5).
//!
//! Declarations: `newestExtensions`, `compareVersions`, `CACHE_TTL_MILLIS`,
//! `FRESH_SCAN_MIN_INTERVAL_MILLIS`, `MAX_INSTALLS`, `MAX_EXTENSION_FOLDERS`,
//! `addInstall`, `extensionIdFor`, `catalogueByExtensionId`, `readManifest`,
//! `shimScriptTarget`, `acpLaunch`, plus the scan helpers
//! (`scanExtensions`, `scanPath`, `userBinCandidates`, `scanUserBins`,
//! `scanConfigHomes`, `desktopBinaryCandidates`). Part 1 (`mod.rs`, #2253)
//! holds the shared catalogue/manifest types. Effects become futures over
//! injected filesystem/path-resolution slices.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use super::{
    CATALOGUE, ExtensionManifest, ExtensionRoot, HarnessCatalogueEntry, parse_extension_manifest,
};

/// `HarnessInstall` (kind/host/path/version fields this part writes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessInstall {
    pub kind: String,
    pub host: Option<String>,
    pub path: String,
    pub version: Option<String>,
}

/// `newestExtensions` (lines 323–334).
pub fn newest_extensions(manifests: &[ExtensionManifest]) -> Vec<ExtensionManifest> {
    let mut seen: Vec<ExtensionManifest> = Vec::new();
    for manifest in manifests {
        let position = seen.iter().position(|current| current.id == manifest.id);
        match position {
            None => seen.push(manifest.clone()),
            Some(index) => {
                if compare_versions(manifest.version.as_deref(), seen[index].version.as_deref()) > 0
                {
                    seen[index] = manifest.clone();
                }
            }
        }
    }
    seen
}

/// `compareVersions` (lines 337–349): numeric dotted comparison, missing sorts first.
pub fn compare_versions(left: Option<&str>, right: Option<&str>) -> i64 {
    if left == right {
        return 0;
    }
    let Some(left) = left else {
        return -1;
    };
    let Some(right) = right else {
        return 1;
    };
    let parse = |value: &str| -> Vec<i64> {
        value
            .split(['.', '-'])
            .map(|part| parse_js_int(part).unwrap_or(i64::MIN))
            .collect()
    };
    let a = parse(left);
    let b = parse(right);
    for index in 0..a.len().max(b.len()) {
        let difference = a.get(index).copied().unwrap_or(0) - b.get(index).copied().unwrap_or(0);
        if !(left == right) && (a.get(index).is_none() || b.get(index).is_none()) {
            // Missing segments count as 0 in TS (`a[index] ?? 0`); NaN only from parseInt.
        }
        if difference != 0 {
            // NaN in TS falls back to localeCompare; i64::MIN sentinel keeps order deterministic here.
            if a.get(index) == Some(&i64::MIN) || b.get(index) == Some(&i64::MIN) {
                return locale_compare(left, right) as i64;
            }
            return difference;
        }
    }
    0
}

fn parse_js_int(part: &str) -> Option<i64> {
    // Number.parseInt(part, 10): leading integer prefix, NaN for none.
    let mut digits = String::new();
    let mut chars = part.chars().peekable();
    if let Some(sign @ ('-' | '+')) = chars.peek() {
        digits.push(*sign);
        chars.next();
    }
    let start = digits.len();
    for character in chars {
        if character.is_ascii_digit() {
            digits.push(character);
        } else {
            break;
        }
    }
    if digits.len() == start {
        return None;
    }
    digits.parse().ok()
}

fn locale_compare(left: &str, right: &str) -> i32 {
    // JS localeCompare fallback for non-numeric segments.
    match left.cmp(right) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

pub const CACHE_TTL_MILLIS: u64 = 30_000;
pub const FRESH_SCAN_MIN_INTERVAL_MILLIS: u64 = 5_000;
pub const MAX_INSTALLS: usize = 6;
pub const MAX_EXTENSION_FOLDERS: usize = 2_000;

/// `addInstall` (lines 356–369): capped, deduped by kind+path.
pub fn add_install(
    found: &mut HashMap<String, Vec<HarnessInstall>>,
    harness_id: &str,
    install: HarnessInstall,
) {
    let installs = found.entry(harness_id.to_string()).or_default();
    if installs.len() >= MAX_INSTALLS {
        return;
    }
    if installs
        .iter()
        .any(|existing| existing.kind == install.kind && existing.path == install.path)
    {
        return;
    }
    installs.push(install);
}

/// `extensionIdFor` (line 371).
pub fn extension_id_for(manifest_id: &str) -> String {
    manifest_id.to_lowercase()
}

/// `catalogueByExtensionId` (lines 373–378): built once from the catalogue.
pub fn catalogue_by_extension_id() -> HashMap<String, HarnessCatalogueEntry> {
    let mut map = HashMap::new();
    for entry in CATALOGUE {
        for extension_id in entry.extension_ids {
            map.insert((*extension_id).to_string(), entry.clone());
        }
    }
    map
}

/// Filesystem slice for manifest reads.
pub type ReadFileStringFn = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>> + Send + Sync,
>;

/// Path-exists probe slice.
pub type FileExistsFn = dyn Fn(&str) -> Pin<Box<dyn Future<Output = bool> + Send>>;

/// Node resolution slice.
pub type ResolveNodeFn = dyn Fn(&str) -> Pin<Box<dyn Future<Output = Option<String>> + Send>>;

/// Owned file-exists probe slice.
pub type FileExistsArcFn =
    Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// Directory-read slice.
pub type ReadDirectoryFn = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<Vec<String>, String>> + Send>>
        + Send
        + Sync,
>;

/// Command-paths resolution slice.
pub type ResolveCommandPathsFn = dyn Fn(&str) -> Pin<Box<dyn Future<Output = Vec<String>> + Send>>;

/// Path-join slice.
pub type JoinPathFn = dyn Fn(&[&str]) -> String;

/// `readManifest` (lines 380–388): empty/unreadable → None.
pub async fn read_manifest(
    read_file: &ReadFileStringFn,
    package_json_path: &str,
) -> Option<ExtensionManifest> {
    let raw = read_file(package_json_path.to_string())
        .await
        .unwrap_or_default();
    if raw.is_empty() {
        None
    } else {
        parse_extension_manifest(&raw)
    }
}

fn join_path(parts: &[&str]) -> String {
    parts.join("/")
}

fn dirname_of(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(at) => &path[..at],
        None => ".",
    }
}

/// `shimScriptTarget` (lines 391–403): npm's Windows shim launches a JS file.
pub async fn shim_script_target(
    read_file: &ReadFileStringFn,
    file_exists: &FileExistsFn,
    shim_path: &str,
) -> Option<String> {
    let raw = read_file(shim_path.to_string()).await.unwrap_or_default();
    let relative = shim_relative_target(&raw)?;
    let script_path = join_path(&[dirname_of(shim_path), &relative.replace('\\', "/")]);
    if file_exists(&script_path).await {
        Some(script_path)
    } else {
        None
    }
}

fn shim_relative_target(raw: &str) -> Option<String> {
    // /"%dp0%\\([^"]+)"\s+%*/ — first capture.
    let marker = "\"%dp0%\\";
    let start = raw.find(marker)? + marker.len();
    let rest = &raw[start..];
    let end = rest.find('"')?;
    let relative = &rest[..end];
    let after = rest[end + 1..].trim_start();
    if !after.starts_with("%*") {
        return None;
    }
    Some(relative.to_string())
}

/// `acpLaunch` result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpLaunch {
    pub command: String,
    pub args: Vec<String>,
}

/// `acpLaunch` (lines 405–421): ACP must spawn the runtime without a shell on win32 shims.
pub async fn acp_launch(
    read_file: &ReadFileStringFn,
    file_exists: &FileExistsFn,
    resolve_node: &ResolveNodeFn,
    executable_path: &str,
    acp_args: &[String],
    platform: &str,
) -> Option<AcpLaunch> {
    let extension = path_extension(executable_path);
    if platform == "win32" && (extension == ".cmd" || extension == ".bat") {
        let script_path = shim_script_target(read_file, file_exists, executable_path).await?;
        let node_path = resolve_node("node").await?;
        let mut args = vec![script_path];
        args.extend(acp_args.iter().cloned());
        return Some(AcpLaunch {
            command: node_path,
            args,
        });
    }
    Some(AcpLaunch {
        command: executable_path.to_string(),
        args: acp_args.to_vec(),
    })
}

fn path_extension(path: &str) -> String {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    match file_name.rfind('.') {
        Some(at) if at > 0 => file_name[at..].to_lowercase(),
        _ => String::new(),
    }
}

/// Filesystem slice for extension scanning.
pub struct ScanExtensionsDeps {
    pub read_directory: ReadDirectoryFn,
    pub read_file: ReadFileStringFn,
    pub file_exists: FileExistsArcFn,
}

/// `scanExtensions` (lines 423–488).
pub async fn scan_extensions(
    deps: &ScanExtensionsDeps,
    roots: &[ExtensionRoot],
    platform: &str,
    found: &mut HashMap<String, Vec<HarnessInstall>>,
) {
    let catalogue = catalogue_by_extension_id();
    let mut folders: Vec<(String, String)> = Vec::new();
    for root in roots {
        if let Ok(entries) = (deps.read_directory)(root.root.clone()).await {
            for entry in entries {
                folders.push((
                    join_path(&[root.root.as_str(), entry.as_str()]),
                    root.host.to_string(),
                ));
            }
        }
    }
    folders.truncate(MAX_EXTENSION_FOLDERS);

    let mut manifests: Vec<(ExtensionManifest, String, String)> = Vec::new();
    for (folder, host) in &folders {
        let manifest_path = join_path(&[folder, "package.json"]);
        if let Some(manifest) = read_manifest(&deps.read_file, &manifest_path).await {
            manifests.push((manifest, folder.clone(), host.clone()));
        }
    }
    let newest = newest_extensions(
        &manifests
            .iter()
            .map(|(manifest, _, _)| manifest.clone())
            .collect::<Vec<_>>(),
    );
    let newest_ids: HashSet<String> = newest.iter().map(|manifest| manifest.id.clone()).collect();

    for (manifest, folder, host) in &manifests {
        if !newest_ids.contains(&manifest.id) {
            continue;
        }
        let Some(entry) = catalogue.get(&extension_id_for(&manifest.id)) else {
            continue;
        };
        add_install(
            found,
            entry.id,
            HarnessInstall {
                kind: "vscode-extension".to_string(),
                host: Some(host.clone()),
                path: folder.clone(),
                version: manifest.version.clone(),
            },
        );
        for binary in entry.bundled_binaries {
            let candidates: Vec<String> = if platform == "win32" {
                vec![
                    join_path(&[folder, "bin", &format!("{binary}.exe")]),
                    join_path(&[folder, "bin", &format!("{binary}.cmd")]),
                    join_path(&[
                        folder,
                        "dist",
                        "node_modules",
                        ".bin",
                        &format!("{binary}.cmd"),
                    ]),
                ]
            } else {
                vec![
                    join_path(&[folder, "bin", binary]),
                    join_path(&[folder, "dist", "node_modules", ".bin", binary]),
                ]
            };
            for candidate in candidates {
                if (deps.file_exists)(&candidate).await {
                    add_install(
                        found,
                        entry.id,
                        HarnessInstall {
                            kind: "cli".to_string(),
                            host: Some(format!("{host} extension")),
                            path: candidate,
                            version: None,
                        },
                    );
                    break;
                }
            }
        }
    }
}

/// `scanPath` (lines 490–516).
pub async fn scan_path(
    found: &mut HashMap<String, Vec<HarnessInstall>>,
    resolve_command_paths: &ResolveCommandPathsFn,
) {
    for entry in CATALOGUE {
        for command in entry.commands {
            let matches = resolve_command_paths(command).await;
            let Some(first) = matches.first() else {
                continue;
            };
            add_install(
                found,
                entry.id,
                HarnessInstall {
                    kind: "cli".to_string(),
                    host: Some(basename(first)),
                    path: first.clone(),
                    version: None,
                },
            );
        }
    }
}

pub fn basename(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

/**
 * Folders where a CLI is often installed without being on the server's PATH: npm's global prefix,
 * bun, scoop, pipx/uv and a tool's own `~/.<tool>/bin`. Checked only for a harness that PATH did
 * not find, so a user whose shell PATH differs from the app's still gets an Enable button.
 */
pub fn user_bin_candidates(input: UserBinCandidatesInput<'_>) -> Vec<String> {
    let app_data = input
        .environment
        .get("APPDATA")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let npm_prefix = input
        .environment
        .get("npm_config_prefix")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let tool_home = input
        .harness_id
        .split('-')
        .next()
        .unwrap_or(input.harness_id);
    let join = |parts: &[&str]| (input.join)(parts);
    let mut folders: Vec<String> = Vec::new();
    if input.platform == "win32" {
        if let Some(app_data) = &app_data {
            folders.push(join(&[app_data, "npm"]));
        }
        if let Some(prefix) = &npm_prefix {
            folders.push(prefix.clone());
        }
        folders.push(join(&[input.home, ".bun", "bin"]));
        folders.push(join(&[input.home, "scoop", "shims"]));
        folders.push(join(&[input.home, ".local", "bin"]));
        folders.push(join(&[input.home, &format!(".{tool_home}"), "bin"]));
    } else {
        if let Some(prefix) = &npm_prefix {
            folders.push(join(&[prefix, "bin"]));
        }
        folders.push(join(&[input.home, ".npm-global", "bin"]));
        folders.push(join(&[input.home, ".bun", "bin"]));
        folders.push(join(&[input.home, ".local", "bin"]));
        folders.push(join(&[input.home, &format!(".{tool_home}"), "bin"]));
        folders.push("/opt/homebrew/bin".to_string());
        folders.push("/usr/local/bin".to_string());
    }
    let mut names: Vec<String> = Vec::new();
    for command in input.commands {
        if input.platform == "win32" {
            names.push(format!("{command}.exe"));
            names.push(format!("{command}.cmd"));
        } else {
            names.push((*command).to_string());
        }
    }
    let mut candidates = Vec::new();
    for folder in &folders {
        for name in &names {
            candidates.push(join(&[folder, name]));
        }
    }
    candidates
}

pub struct UserBinCandidatesInput<'a> {
    pub home: &'a str,
    pub platform: &'a str,
    pub environment: &'a std::collections::HashMap<String, String>,
    pub join: &'a JoinPathFn,
    pub harness_id: &'a str,
    pub commands: &'a [&'a str],
}

/// `scanUserBins` (lines 560–588).
pub async fn scan_user_bins(input: ScanUserBinsInput<'_>) -> Result<(), String> {
    for entry in CATALOGUE {
        let installs = input.found.get(entry.id);
        let has_cli = installs.is_some_and(|installs| {
            installs
                .iter()
                .any(|install| install.kind == "cli" || install.kind == "desktop-app")
        });
        if has_cli {
            continue;
        }
        for candidate in user_bin_candidates(UserBinCandidatesInput {
            home: input.home,
            platform: input.platform,
            environment: input.environment,
            join: input.join,
            harness_id: entry.id,
            commands: entry.commands,
        }) {
            if (input.file_exists)(&candidate).await {
                add_install(
                    input.found,
                    entry.id,
                    HarnessInstall {
                        kind: "cli".to_string(),
                        host: Some(basename(&candidate)),
                        path: candidate,
                        version: None,
                    },
                );
                break;
            }
        }
    }
    Ok(())
}

pub struct ScanUserBinsInput<'a> {
    pub home: &'a str,
    pub platform: &'a str,
    pub environment: &'a std::collections::HashMap<String, String>,
    pub join: &'a JoinPathFn,
    pub found: &'a mut HashMap<String, Vec<HarnessInstall>>,
    pub file_exists: &'a FileExistsFn,
}

/// `scanConfigHomes` (lines 590–617).
pub async fn scan_config_homes(
    home: &str,
    found: &mut HashMap<String, Vec<HarnessInstall>>,
    file_exists: &FileExistsFn,
) {
    for entry in CATALOGUE {
        for relative in entry.config_homes {
            let folder = join_path(&[home, relative]);
            if file_exists(&folder).await {
                add_install(
                    found,
                    entry.id,
                    HarnessInstall {
                        kind: "config-folder".to_string(),
                        host: None,
                        path: folder,
                        version: None,
                    },
                );
            }
        }
    }
}

/// `desktopBinaryCandidates` (lines 619–647).
pub fn desktop_binary_candidates(
    platform: &str,
    environment: &std::collections::HashMap<String, String>,
    join: &JoinPathFn,
) -> Vec<(String, String, String)> {
    let mut candidates: Vec<(String, String, String)> = Vec::new();
    if platform == "win32" {
        if let Some(local_app_data) = environment
            .get("LOCALAPPDATA")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            candidates.push((
                "opencode".to_string(),
                "OpenCode desktop".to_string(),
                join(&[
                    &local_app_data,
                    "Programs",
                    "@opencodedesktop",
                    "resources",
                    "opencode-cli.exe",
                ]),
            ));
        }
        if let Some(program_files) = environment
            .get("ProgramFiles")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            candidates.push((
                "opencode".to_string(),
                "OpenCode desktop".to_string(),
                join(&[&program_files, "OpenCode", "resources", "opencode-cli.exe"]),
            ));
        }
    }
    candidates
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn manifest(id: &str, version: Option<&str>) -> ExtensionManifest {
        ExtensionManifest {
            id: id.to_string(),
            name: id.rsplit('.').next().unwrap_or(id).to_string(),
            version: version.map(str::to_string),
        }
    }

    // TS: newestExtensions / compareVersions branches (part-2 slice)
    #[test]
    fn newest_extensions_keeps_highest_version_per_id() {
        let manifests = vec![
            manifest("a", Some("1.0.0")),
            manifest("a", Some("1.2.0")),
            manifest("a", Some("1.1.0")),
            manifest("b", None),
            manifest("b", Some("0.1")),
        ];
        let newest = newest_extensions(&manifests);
        assert_eq!(newest.len(), 2);
        let a = newest.iter().find(|entry| entry.id == "a").expect("a");
        assert_eq!(a.version.as_deref(), Some("1.2.0"));
        let b = newest.iter().find(|entry| entry.id == "b").expect("b");
        assert_eq!(b.version.as_deref(), Some("0.1"), "present beats missing");
        assert!(newest_extensions(&[]).is_empty());
    }

    #[test]
    fn compare_versions_handles_missing_and_dotted_parts() {
        assert_eq!(compare_versions(None, None), 0);
        assert_eq!(compare_versions(None, Some("1.0")), -1);
        assert_eq!(compare_versions(Some("1.0"), None), 1);
        assert_eq!(compare_versions(Some("1.2.3"), Some("1.2.3")), 0);
        assert!(compare_versions(Some("1.10.0"), Some("1.2.0")) > 0);
        assert!(compare_versions(Some("1.2"), Some("1.2.1")) < 0);
        assert!(compare_versions(Some("2.0"), Some("10.0")) < 0);
        assert!(compare_versions(Some("1.0-beta"), Some("1.0")) != 0);
        assert_eq!(CACHE_TTL_MILLIS, 30_000);
        assert_eq!(FRESH_SCAN_MIN_INTERVAL_MILLIS, 5_000);
        assert_eq!(MAX_INSTALLS, 6);
        assert_eq!(MAX_EXTENSION_FOLDERS, 2_000);
    }

    #[test]
    fn add_install_caps_and_dedupes() {
        let mut found: HashMap<String, Vec<HarnessInstall>> = HashMap::new();
        let install = |path: &str| HarnessInstall {
            kind: "cli".to_string(),
            host: None,
            path: path.to_string(),
            version: None,
        };
        for index in 0..8 {
            add_install(&mut found, "codex", install(&format!("/bin/{index}")));
        }
        assert_eq!(found["codex"].len(), MAX_INSTALLS);
        add_install(&mut found, "codex", install("/bin/0"));
        assert_eq!(
            found["codex"].len(),
            MAX_INSTALLS,
            "duplicate kind+path ignored"
        );
        add_install(
            &mut found,
            "codex",
            HarnessInstall {
                kind: "desktop-app".to_string(),
                host: None,
                path: "/bin/0".to_string(),
                version: None,
            },
        );
        assert_eq!(
            found["codex"].len(),
            MAX_INSTALLS,
            "cap applies per harness regardless of kind"
        );
    }

    #[test]
    fn user_bin_candidates_follow_platform_rules() {
        let join = |parts: &[&str]| parts.join("/");
        let empty_env: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let linux = user_bin_candidates(UserBinCandidatesInput {
            home: "/home/u",
            platform: "linux",
            environment: &empty_env,
            join: &join,
            harness_id: "claude-code",
            commands: &["claude"],
        });
        assert!(linux.contains(&"/home/u/.npm-global/bin/claude".to_string()));
        assert!(linux.contains(&"/home/u/.claude/bin/claude".to_string()));
        assert!(linux.contains(&"/opt/homebrew/bin/claude".to_string()));
        assert!(linux.contains(&"/usr/local/bin/claude".to_string()));

        let win_env: std::collections::HashMap<String, String> = std::collections::HashMap::from([
            (
                "APPDATA".to_string(),
                r"C:\Users\u\AppData\Roaming".to_string(),
            ),
            (
                "npm_config_prefix".to_string(),
                r"C:\npm-prefix".to_string(),
            ),
        ]);
        let win = user_bin_candidates(UserBinCandidatesInput {
            home: "/home/u",
            platform: "win32",
            environment: &win_env,
            join: &join,
            harness_id: "opencode",
            commands: &["opencode"],
        });
        assert!(win.contains(&r"C:\Users\u\AppData\Roaming/npm/opencode.exe".to_string()));
        assert!(win.contains(&r"C:\npm-prefix/opencode.cmd".to_string()));
        assert!(win.contains(&"/home/u/scoop/shims/opencode.exe".to_string()));
    }

    #[test]
    fn desktop_candidates_and_shim_target_parsing() {
        let join = |parts: &[&str]| parts.join("\\");
        let env: std::collections::HashMap<String, String> = std::collections::HashMap::from([
            (
                "LOCALAPPDATA".to_string(),
                r"C:\Users\u\AppData\Local".to_string(),
            ),
            ("ProgramFiles".to_string(), r"C:\Program Files".to_string()),
        ]);
        let candidates = desktop_binary_candidates("win32", &env, &join);
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].0, "opencode");
        assert_eq!(candidates[0].1, "OpenCode desktop");
        assert!(
            candidates[0].2.ends_with("opencode-cli.exe"),
            "{}",
            candidates[0].2
        );
        assert!(desktop_binary_candidates("linux", &env, &join).is_empty());

        assert_eq!(
            shim_relative_target(r#""%dp0%\..\node_modules\agent-device\cli.js" %*"#).as_deref(),
            Some(r"..\node_modules\agent-device\cli.js")
        );
        assert_eq!(shim_relative_target("no shim here"), None);
        assert_eq!(extension_id_for("Some.Extension"), "some.extension");
    }
}
