//! What `t3 uninstall --all` removes outside the home, and whether the home may go whole.

use std::path::{Path, PathBuf};

use ortres_paths::{is_absolute_path, normalize_posix_path, normalize_win32_path};

use super::Failure;
use super::home::{Home, Host};

/// In the first 16 KiB of a launcher that the desktop app wrote.
const DESKTOP_SHIM_MARKERS: [&str; 2] = [
    "Written by Ortres: runs the desktop app's bundled t3 CLI.",
    "Written by T3 Code: runs the desktop app's bundled t3 CLI.",
];
const MAX_SHIM_BYTES: u64 = 16_384;
const APP_DATA_PROFILES: [&str; 9] = [
    "t3code-v2",
    "t3code-dev",
    "t3code",
    "Ortres",
    "Ortres (Beta)",
    "Ortres (Nightly)",
    "Ortres (Dev)",
    "T3 Code (Alpha)",
    "T3 Code (Dev)",
];
const MAC_APPS: [&str; 3] = ["Ortres.app", "Ortres (Beta).app", "Ortres (Nightly).app"];
const MAC_CACHES: [&str; 8] = [
    "com.m3code.m3code",
    "com.m3code.m3code.ShipIt",
    "Ortres",
    "Ortres (Beta)",
    "Ortres (Nightly)",
    "Ortres (Dev)",
    "com.t3tools.t3code",
    "com.t3tools.t3code.ShipIt",
];
const MAC_PREFERENCES: [&str; 3] = [
    "com.m3code.m3code.plist",
    "com.m3code.m3code.helper.plist",
    "com.t3tools.t3code.plist",
];
const MAC_SAVED_STATES: [&str; 2] = [
    "com.m3code.m3code.savedState",
    "com.t3tools.t3code.savedState",
];
const MAC_LOGS: [&str; 5] = [
    "Ortres",
    "Ortres (Beta)",
    "Ortres (Nightly)",
    "Ortres (Dev)",
    "t3code-v2",
];
const MAC_BUNDLES: [&str; 2] = ["com.m3code.m3code", "com.t3tools.t3code"];
const LINUX_CACHES: [&str; 4] = ["m3code", "Ortres", "t3code", "t3code-v2"];
const LINUX_DATA: [&str; 3] = [
    "applications/m3code-url-handler.desktop",
    "applications/t3code-url-handler.desktop",
    "gnome-shell/extensions/snap-shot@t3.codes",
];
const WINDOWS_LOCAL_APP_DATA: [&str; 4] = [
    "Ortres",
    "m3code-updater",
    "t3code-updater",
    "Programs\\Ortres",
];

/// Whether `folder` is `path` or above it. Case is ignored: it only ever keeps more.
fn holds(folder: &str, path: &str) -> bool {
    let parts = |text: &str| -> Vec<String> {
        let parts = text.split(['/', '\\']).filter(|part| !part.is_empty());
        parts.map(str::to_lowercase).collect()
    };
    parts(path).starts_with(&parts(folder))
}

/// `collectCompleteRemovalCandidates`: the desktop app with its profiles, caches, and settings,
/// whether or not they are there. `variable` is the environment, where a relative folder counts
/// as none.
pub fn candidates<'a>(
    platform: &str,
    home: &str,
    variable: impl Fn(&str) -> Option<&'a str>,
) -> Vec<String> {
    let separator = if platform == "win32" { '\\' } else { '/' };
    let join = |folder: &str, name: &str| {
        let joined = format!("{folder}{separator}{name}");
        if platform == "win32" {
            normalize_win32_path(&joined)
        } else {
            normalize_posix_path(&joined)
        }
    };
    let named = |name: &str, usual: &str| match variable(name).map(str::trim) {
        Some(folder) if is_absolute_path(folder) => folder.to_owned(),
        _ => join(home, usual),
    };
    let app_data = match platform {
        "win32" => named("APPDATA", "AppData\\Roaming"),
        "darwin" => join(home, "Library/Application Support"),
        _ => named("XDG_CONFIG_HOME", ".config"),
    };
    let mut found = Vec::new();
    let mut add = |folder: &str, names: &[&str]| {
        for name in names {
            let path = join(folder, name);
            if !holds(&path, home) && !holds(&path, &app_data) && !found.contains(&path) {
                found.push(path);
            }
        }
    };
    add(&app_data, &APP_DATA_PROFILES);
    match platform {
        "darwin" => {
            for app in MAC_APPS {
                add("/Applications", &[app]);
                add(&join(home, "Applications"), &[app]);
            }
            let library = |name: &str| join(home, &format!("Library/{name}"));
            add(&library("Caches"), &MAC_CACHES);
            add(&library("Preferences"), &MAC_PREFERENCES);
            add(&library("Saved Application State"), &MAC_SAVED_STATES);
            add(&library("Logs"), &MAC_LOGS);
            for bundle in MAC_BUNDLES {
                add(&library("HTTPStorages"), &[bundle]);
                add(&library("WebKit"), &[bundle]);
            }
        }
        "linux" => {
            add(&named("XDG_CACHE_HOME", ".cache"), &LINUX_CACHES);
            add(&named("XDG_DATA_HOME", ".local/share"), &LINUX_DATA);
        }
        "win32" => {
            let local = named("LOCALAPPDATA", "AppData\\Local");
            add(&local, &WINDOWS_LOCAL_APP_DATA);
        }
        _ => {}
    }
    found
}

/// Those of [`candidates`] that are there, a link as itself.
pub fn found(platform: &str, host: &Host) -> Vec<PathBuf> {
    let candidates = candidates(platform, &host.home_directory, |name| host.variable(name));
    let paths = candidates.into_iter().map(PathBuf::from);
    paths
        .filter(|path| std::fs::symlink_metadata(path).is_ok())
        .collect()
}

pub fn is_desktop_shim(path: &Path) -> bool {
    let is_small =
        std::fs::metadata(path).is_ok_and(|found| found.is_file() && found.len() <= MAX_SHIM_BYTES);
    let text = is_small.then(|| std::fs::read(path).ok()).flatten();
    let text = text.map(|text| String::from_utf8_lossy(&text).into_owned());
    text.is_some_and(|text| {
        let mut markers = DESKTOP_SHIM_MARKERS.iter();
        markers.any(|marker| text.contains(marker))
    })
}

/// `findDesktopShimLaunchers`.
pub fn desktop_shims(platform: &str, host: &Host) -> Vec<PathBuf> {
    let home = Path::new(&host.home_directory);
    let mut folders = vec![home.join(".local").join("bin")];
    if platform != "win32" {
        folders.push(home.join("bin"));
    }
    if platform == "darwin" {
        folders.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    }
    let names = if platform == "win32" {
        ["m3.cmd", "t3.cmd"]
    } else {
        ["m3", "t3"]
    };
    let shims = folders
        .iter()
        .flat_map(|folder| names.map(|name| folder.join(name)));
    shims.filter(|shim| is_desktop_shim(shim)).collect()
}

/// Node deletes whatever folder it is given.
pub fn refuse_other_folder(home: &Home, host: &Host) -> Result<(), Failure> {
    let folder = &home.base_dir;
    let shown = folder.display();
    let real = |path: &Path| {
        let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        real.to_string_lossy().into_owned()
    };
    if holds(&real(folder), &real(Path::new(&host.home_directory))) {
        return Err(Failure::from(format!(
            "{shown} holds your home folder, so nothing was removed. Pass --base-dir with the folder of Ortres alone."
        )));
    }
    let entries = std::fs::read_dir(folder)
        .map_err(|error| format!("Could not read {shown}: {error}. Nothing was removed."))?;
    let is_empty = entries.count() == 0;
    let is_home = ["userdata", "runtime", "dev"]
        .iter()
        .any(|name| folder.join(name).is_dir());
    if !is_empty && !is_home {
        return Err(Failure::from(format!(
            "{shown} does not look like a T3 home, so nothing was removed."
        )));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::Value;

    use super::*;

    const NODE: &str = include_str!("../../../../fixtures/golden/command_line/uninstall.json");

    #[test]
    fn names_the_places_that_node_names() {
        let golden: Value = serde_json::from_str(NODE).unwrap();
        for case in golden.as_array().unwrap() {
            let text = |name: &str| case[name].as_str().unwrap();
            let names = candidates(text("platform"), text("homeDir"), |name| {
                case["env"][name].as_str()
            });
            let expected: Vec<String> = serde_json::from_value(case["paths"].clone()).unwrap();
            assert_eq!(names, expected, "{case}");
        }
    }

    #[test]
    fn never_names_a_folder_that_holds_the_home() {
        let config = |name: &str| (name == "XDG_CONFIG_HOME").then_some("/home");
        let names = candidates("linux", "/home/Ortres", config);
        assert!(!names.contains(&"/home/Ortres".to_owned()));
        assert!(names.contains(&"/home/t3code".to_owned()));
    }

    #[test]
    fn takes_a_relative_folder_for_none() {
        let relative = candidates("linux", "/home/me", |_| Some("made/up"));
        assert_eq!(relative, candidates("linux", "/home/me", |_| None));
    }
}
