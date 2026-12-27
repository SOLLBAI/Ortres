//! `scanHarnesses` of `apps/server/src/provider/HarnessDiscovery.ts` and what it calls. It only
//! reads this machine's files, so it runs as one blocking pass.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use ortres_fs::read_file::{resolve_absolute, separator};
use ortres_shared::js_text::{js_trim, locale_compare};
use ortres_shared::shell::resolve_command_path::resolve_command_paths_for_platform;

use super::scan_desktop_apps::{
    AcpLaunch, HarnessDiscoveryResult, HarnessInstall, INSTALL_KIND_CLI,
    INSTALL_KIND_CONFIG_FOLDER, INSTALL_KIND_DESKTOP_APP, INSTALL_KIND_VSCODE_EXTENSION,
    to_harnesses,
};
use super::{
    CATALOGUE, ExtensionManifest, ExtensionRoot, HarnessCatalogueEntry, extension_roots,
    parse_extension_manifest,
};

pub const MAX_INSTALLS: usize = 6;
pub const MAX_EXTENSION_FOLDERS: usize = 2_000;

/// What the scan reads from the host.
pub struct ScanHost {
    pub home: String,
    /// `process.platform`.
    pub platform: String,
    pub environment: HashMap<String, String>,
}

type Found = HashMap<String, Vec<HarnessInstall>>;

/// `newestExtensions`, as positions in `manifests`: the highest version of each id.
pub fn newest_extensions(manifests: &[ExtensionManifest]) -> Vec<usize> {
    let mut newest: Vec<usize> = Vec::new();
    let mut positions: HashMap<&str, usize> = HashMap::new();
    for (index, manifest) in manifests.iter().enumerate() {
        match positions.get(manifest.id.as_str()) {
            None => {
                positions.insert(&manifest.id, newest.len());
                newest.push(index);
            }
            Some(&at) => {
                let current = manifests[newest[at]].version.as_deref();
                if compare_versions(manifest.version.as_deref(), current) == Ordering::Greater {
                    newest[at] = index;
                }
            }
        }
    }
    newest
}

/// `compareVersions`: numeric dotted comparison, a missing version first.
pub fn compare_versions(left: Option<&str>, right: Option<&str>) -> Ordering {
    let (left, right) = match (left, right) {
        (Some(left), Some(right)) if left != right => (left, right),
        _ => return left.is_some().cmp(&right.is_some()),
    };
    let parse =
        |value: &str| -> Vec<Option<f64>> { value.split(['.', '-']).map(parse_js_int).collect() };
    let (a, b) = (parse(left), parse(right));
    for index in 0..a.len().max(b.len()) {
        let part = |parts: &[Option<f64>]| parts.get(index).copied().unwrap_or(Some(0.0));
        let (Some(a), Some(b)) = (part(&a), part(&b)) else {
            return locale_compare(left, right);
        };
        match a.partial_cmp(&b) {
            Some(Ordering::Equal) => {}
            Some(order) => return order,
            // Two numbers past `f64`: `Infinity - Infinity` is `NaN` too.
            None => return locale_compare(left, right),
        }
    }
    Ordering::Equal
}

/// `Number.parseInt(part, 10)`; `None` for `NaN`.
fn parse_js_int(part: &str) -> Option<f64> {
    let text = part.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let digits_at = usize::from(text.starts_with(['+', '-']));
    let end = text[digits_at..]
        .find(|c: char| !c.is_ascii_digit())
        .map_or(text.len(), |at| digits_at + at);
    text[..end].parse().ok()
}

/// `addInstall`: capped, one per kind and path.
pub fn add_install(found: &mut Found, harness_id: &str, install: HarnessInstall) {
    let installs = found.entry(harness_id.to_owned()).or_default();
    if installs.len() >= MAX_INSTALLS
        || installs
            .iter()
            .any(|existing| existing.kind == install.kind && existing.path == install.path)
    {
        return;
    }
    installs.push(install);
}

fn install(kind: &str, host: Option<String>, path: String) -> HarnessInstall {
    HarnessInstall {
        kind: kind.to_owned(),
        host,
        path,
        version: None,
    }
}

/// `path.join` of plain parts.
fn join(parts: &[&str]) -> String {
    let mut path = PathBuf::new();
    for part in parts {
        path.extend(Path::new(part).components());
    }
    path.to_string_lossy().into_owned()
}

fn basename(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

/// `readFileString`, `""` when it cannot be read. A pipe or device is not read.
fn read_text(path: &str) -> String {
    if !std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return String::new();
    }
    std::fs::read(path).map_or_else(
        |_| String::new(),
        |bytes| String::from_utf8_lossy(&bytes).into_owned(),
    )
}

fn scan_config_homes(home: &str, found: &mut Found) {
    for entry in CATALOGUE {
        for relative in entry.config_homes {
            let folder = join(&[home, relative]);
            if exists(&folder) {
                let kind = INSTALL_KIND_CONFIG_FOLDER;
                add_install(found, entry.id, install(kind, None, folder));
            }
        }
    }
}

/// `desktopBinaryCandidates`: harness, host and path.
pub fn desktop_binary_candidates(
    platform: &str,
    environment: &HashMap<String, String>,
    join: &dyn Fn(&[&str]) -> String,
) -> Vec<(&'static str, &'static str, String)> {
    let mut candidates = Vec::new();
    if platform != "win32" {
        return candidates;
    }
    let variable = |name: &str| environment.get(name).map(|value| js_trim(value));
    if let Some(local_app_data) = variable("LOCALAPPDATA") {
        let parts = [
            local_app_data,
            "Programs",
            "@opencodedesktop",
            "resources",
            "opencode-cli.exe",
        ];
        candidates.push(("opencode", "OpenCode desktop", join(&parts)));
    }
    if let Some(program_files) = variable("ProgramFiles").filter(|value| !value.is_empty()) {
        let parts = [program_files, "OpenCode", "resources", "opencode-cli.exe"];
        candidates.push(("opencode", "OpenCode desktop", join(&parts)));
    }
    candidates
}

fn scan_desktop_apps(host: &ScanHost, found: &mut Found) {
    for (id, label, path) in desktop_binary_candidates(&host.platform, &host.environment, &join) {
        if exists(&path) {
            let kind = INSTALL_KIND_DESKTOP_APP;
            add_install(found, id, install(kind, Some(label.to_owned()), path));
        }
    }
}

fn command_paths(command: &str, host: &ScanHost) -> Vec<String> {
    resolve_command_paths_for_platform(command, &host.platform, &host.environment, |_| false)
}

fn scan_path(host: &ScanHost, found: &mut Found) {
    for entry in CATALOGUE {
        for command in entry.commands {
            if let Some(first) = command_paths(command, host).into_iter().next() {
                let name = Some(basename(&first));
                add_install(found, entry.id, install(INSTALL_KIND_CLI, name, first));
            }
        }
    }
}

/// `userBinCandidates`: folders where a CLI is often installed without being on the server's
/// `PATH`.
pub fn user_bin_candidates(
    host: &ScanHost,
    join: &dyn Fn(&[&str]) -> String,
    harness_id: &str,
    commands: &[&str],
) -> Vec<String> {
    let variable = |name: &str| {
        let value = host.environment.get(name).map(|value| js_trim(value));
        value.filter(|value| !value.is_empty())
    };
    let home = host.home.as_str();
    let tool_home = format!(".{}", harness_id.split('-').next().unwrap_or(harness_id));
    let windows = host.platform == "win32";
    let mut folders = Vec::new();
    if windows {
        if let Some(app_data) = variable("APPDATA") {
            folders.push(join(&[app_data, "npm"]));
        }
        if let Some(prefix) = variable("npm_config_prefix") {
            folders.push(prefix.to_owned());
        }
        folders.push(join(&[home, ".bun", "bin"]));
        folders.push(join(&[home, "scoop", "shims"]));
        folders.push(join(&[home, ".local", "bin"]));
        folders.push(join(&[home, &tool_home, "bin"]));
    } else {
        if let Some(prefix) = variable("npm_config_prefix") {
            folders.push(join(&[prefix, "bin"]));
        }
        folders.push(join(&[home, ".npm-global", "bin"]));
        folders.push(join(&[home, ".bun", "bin"]));
        folders.push(join(&[home, ".local", "bin"]));
        folders.push(join(&[home, &tool_home, "bin"]));
        folders.push("/opt/homebrew/bin".to_owned());
        folders.push("/usr/local/bin".to_owned());
    }
    let names: Vec<String> = commands
        .iter()
        .flat_map(|command| {
            if windows {
                vec![format!("{command}.exe"), format!("{command}.cmd")]
            } else {
                vec![(*command).to_owned()]
            }
        })
        .collect();
    folders
        .iter()
        .flat_map(|folder| names.iter().map(move |name| join(&[folder, name])))
        .collect()
}

fn scan_user_bins(host: &ScanHost, found: &mut Found) {
    for entry in CATALOGUE {
        let has_binary = found.get(entry.id).is_some_and(|installs| {
            installs.iter().any(|install| {
                install.kind == INSTALL_KIND_CLI || install.kind == INSTALL_KIND_DESKTOP_APP
            })
        });
        if has_binary {
            continue;
        }
        let candidates = user_bin_candidates(host, &join, entry.id, entry.commands);
        if let Some(candidate) = candidates.into_iter().find(|candidate| exists(candidate)) {
            let name = Some(basename(&candidate));
            add_install(found, entry.id, install(INSTALL_KIND_CLI, name, candidate));
        }
    }
}

fn catalogue_entry(manifest_id: &str) -> Option<&'static HarnessCatalogueEntry> {
    let id = manifest_id.to_lowercase();
    // The last entry wins, as a `Map` filled in order does.
    CATALOGUE
        .iter()
        .rev()
        .find(|entry| entry.extension_ids.contains(&id.as_str()))
}

/// The folders of a folder, in the order libuv's `scandir` gives them.
fn entries(root: &str) -> Vec<String> {
    let Ok(listed) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut names: Vec<_> = listed
        .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
        .collect();
    names.sort();
    names
        .iter()
        .map(|name| join(&[root, &name.to_string_lossy()]))
        .collect()
}

fn scan_extensions(roots: &[ExtensionRoot], platform: &str, found: &mut Found) {
    let folders = roots
        .iter()
        .flat_map(|root| {
            entries(&root.root)
                .into_iter()
                .map(|folder| (folder, root.host))
        })
        .take(MAX_EXTENSION_FOLDERS);
    let mut manifests = Vec::new();
    let mut places = Vec::new();
    for (folder, host) in folders {
        let raw = read_text(&join(&[&folder, "package.json"]));
        if let Some(manifest) = parse_extension_manifest(&raw) {
            manifests.push(manifest);
            places.push((folder, host));
        }
    }
    let mut newest = newest_extensions(&manifests);
    newest.sort_unstable();
    for index in newest {
        let (manifest, (folder, host)) = (&manifests[index], &places[index]);
        let Some(entry) = catalogue_entry(&manifest.id) else {
            continue;
        };
        let mut extension = install(
            INSTALL_KIND_VSCODE_EXTENSION,
            Some((*host).to_owned()),
            folder.clone(),
        );
        extension.version.clone_from(&manifest.version);
        add_install(found, entry.id, extension);
        for binary in entry.bundled_binaries {
            let bin = |name: &str| join(&[folder, "bin", name]);
            let module = |name: &str| join(&[folder, "dist", "node_modules", ".bin", name]);
            let candidates = if platform == "win32" {
                let (exe, cmd) = (format!("{binary}.exe"), format!("{binary}.cmd"));
                vec![bin(&exe), bin(&cmd), module(&cmd)]
            } else {
                vec![bin(binary), module(binary)]
            };
            if let Some(candidate) = candidates.into_iter().find(|candidate| exists(candidate)) {
                let label = Some(format!("{host} extension"));
                add_install(found, entry.id, install(INSTALL_KIND_CLI, label, candidate));
            }
        }
    }
}

/// The script of npm's Windows shim: the first `/"%dp0%\\([^"]+)"\s+%\*/`.
pub fn shim_relative_target(raw: &str) -> Option<&str> {
    const MARKER: &str = "\"%dp0%\\";
    raw.match_indices(MARKER).find_map(|(at, _)| {
        let rest = &raw[at + MARKER.len()..];
        let (relative, after) = rest.split_once('"')?;
        let arguments = after.trim_start();
        (!relative.is_empty() && arguments.len() < after.len() && arguments.starts_with("%*"))
            .then_some(relative)
    })
}

/// npm's Windows shim launches a JS file; ACP must spawn the runtime without a shell.
fn shim_script_target(shim_path: &str) -> Option<String> {
    let raw = read_text(shim_path);
    let relative = shim_relative_target(&raw)?;
    let folder = Path::new(shim_path)
        .parent()?
        .to_string_lossy()
        .into_owned();
    let mut script = folder;
    for part in relative.split('\\') {
        script.push(separator());
        script.push_str(part);
    }
    let script = resolve_absolute(&script);
    exists(&script).then_some(script)
}

fn acp_launch(executable: &str, acp_args: &[&str], host: &ScanHost) -> Option<AcpLaunch> {
    let extension = Path::new(executable)
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase());
    let mut args: Vec<String> = acp_args.iter().map(|arg| (*arg).to_owned()).collect();
    if host.platform == "win32" && matches!(extension.as_deref(), Some("cmd" | "bat")) {
        args.insert(0, shim_script_target(executable)?);
        let command = command_paths("node", host).into_iter().next()?;
        return Some(AcpLaunch { command, args });
    }
    Some(AcpLaunch {
        command: executable.to_owned(),
        args,
    })
}

/// `scanHarnesses`. `scanned_at` is the clock's answer in ISO form.
pub fn scan_harnesses(host: &ScanHost, scanned_at: String) -> HarnessDiscoveryResult {
    let mut found = Found::new();
    let roots = extension_roots(&host.home, &host.platform, join);
    scan_config_homes(&host.home, &mut found);
    scan_desktop_apps(host, &mut found);
    scan_path(host, &mut found);
    scan_user_bins(host, &mut found);
    // Extensions last: a bundled binary is the most specific evidence and is not repeated.
    scan_extensions(&roots, &host.platform, &mut found);

    let mut launches = HashMap::new();
    for entry in CATALOGUE {
        let (Some(acp_args), Some(installs)) = (entry.acp_args, found.get(entry.id)) else {
            continue;
        };
        let of_kind = |kind: &str| installs.iter().find(|install| install.kind == kind);
        let Some(executable) =
            of_kind(INSTALL_KIND_DESKTOP_APP).or_else(|| of_kind(INSTALL_KIND_CLI))
        else {
            continue;
        };
        if let Some(launch) = acp_launch(&executable.path, acp_args, host) {
            launches.insert(entry.id.to_owned(), launch);
        }
    }
    HarnessDiscoveryResult {
        harnesses: to_harnesses(&found, &launches),
        scanned_at,
        scanned_roots: roots.into_iter().map(|root| root.root).collect(),
    }
}

#[cfg(test)]
#[path = "scan_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
