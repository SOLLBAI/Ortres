#![allow(dead_code)]

//! Port of `packages/shared/src/editor.ts` (243 lines).
//!
//! The `EDITORS` contract array is not generated into `ortres-types` as a
//! descriptor, so `Editor` here is the input shape this file consumes
//! (`id`, `label`, `commands`, `baseArgs`, `launchStyle`) with the exact
//! field values from `packages/contracts/src/editor.ts`; it is not a
//! contract copy. [`EditorResolutionSeams`] holds the command lookups of `shell.ts`, the spawner
//! for the `--version` probe and the system directories; `for_platform` wires the real ones.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use icu_collator::Collator;

use crate::shell::resolve_command_path::resolve_command_paths_for_platform;
use crate::shell::resolve_command_path_on;

/// `EditorLaunchStyle` literals (contracts).
pub type EditorLaunchStyle = &'static str;

/// `(typeof EDITORS)[number]` input shape consumed by this file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Editor {
    pub id: String,
    pub label: String,
    /// `null` for file-manager; the TS returns `Option.none()` early.
    pub commands: Option<Vec<String>>,
    pub base_args: Vec<String>,
    pub launch_style: EditorLaunchStyle,
}

/// The nearest Zed folder identifies the channel, even below a user named zedpreview.
pub fn is_prerelease_zed_path(file_path: &str) -> bool {
    let parts: Vec<&str> = file_path.split(['\\', '/']).collect();
    let install = parts[..parts.len().saturating_sub(1)]
        .iter()
        .rev()
        .find(|folder| folder.to_lowercase().contains("zed"))
        .map(|folder| folder.to_lowercase());
    matches!(&install, Some(name) if name.contains("nightly") || name.contains("preview"))
}

const INSTALL_NAMES: &[(&str, &[&str])] = &[
    ("vscode", &["Visual Studio Code"]),
    ("vscode-insiders", &["Visual Studio Code - Insiders"]),
    // `Antigravity.app` is the separate Hub, not the IDE.
    ("antigravity", &["Antigravity IDE"]),
    (
        "idea",
        &[
            "IntelliJ IDEA",
            "IntelliJ IDEA CE",
            "IntelliJ IDEA Ultimate",
        ],
    ),
    ("pycharm", &["PyCharm", "PyCharm CE"]),
    ("rider", &["Rider", "JetBrains Rider"]),
];

/// Prefix-only matches could select Insiders when resolving stable VS Code.
pub fn is_versioned_bundle(entry: &str, name: &str) -> bool {
    if !entry.starts_with(&format!("{name} ")) || !entry.ends_with(".app") {
        return false;
    }
    let middle = &entry[name.len() + 1..entry.len() - ".app".len()];
    !middle.is_empty()
        && middle.chars().next().is_some_and(|c| c.is_ascii_digit())
        && middle.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// OpenZFS's event daemon is also named zed, and the Cursor Agent CLI
/// installs a cursor script that fails without an IDE behind it; both
/// reject `--version` instead of starting.
pub async fn is_editor_command(command: &str, is_zed: bool, probe: &VersionProbe) -> bool {
    // A slow first start after an update must not hide a working Cursor.
    match tokio::time::timeout(Duration::from_secs(2), probe(command.to_owned())).await {
        Ok(Some((stdout, 0))) => !is_zed || stdout.starts_with("Zed"),
        Ok(_) => false,
        Err(_) => !is_zed,
    }
}

type ResolveOne = dyn Fn(&str, &HashMap<String, String>) -> Option<String> + Send + Sync;
type ResolveMany =
    dyn Fn(&str, &HashMap<String, String>, &dyn Fn(&str) -> bool) -> Vec<String> + Send + Sync;
type IsAvailable = dyn Fn(&str, &HashMap<String, String>) -> bool + Send + Sync;

/// Runs `<command> --version`: its stdout and exit code, or `None` when it cannot run. Dropping
/// the future must end the child.
pub type VersionProbe =
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Option<(String, i64)>> + Send>> + Send + Sync;

pub struct EditorResolutionSeams {
    pub resolve_command_path: Box<ResolveOne>,
    /// Matches in PATH order, up to the first one the predicate accepts.
    pub resolve_command_paths: Box<ResolveMany>,
    pub is_command_available: Box<IsAvailable>,
    pub probe_version: Box<VersionProbe>,
    /// Where a fixed system directory such as `/Applications` is looked up.
    pub system_directory: Box<dyn Fn(&str) -> String + Send + Sync>,
}

impl EditorResolutionSeams {
    /// The lookups of `shell.ts` for `platform`.
    pub fn for_platform(platform: &str, probe_version: Box<VersionProbe>) -> Self {
        let [one, many, available] = [platform; 3].map(str::to_owned);
        Self {
            resolve_command_path: Box::new(move |command, env| {
                resolve_command_path_on(&one, command, env)
            }),
            resolve_command_paths: Box::new(move |command, env, until| {
                resolve_command_paths_for_platform(command, &many, env, until)
            }),
            is_command_available: Box::new(move |command, env| {
                resolve_command_path_on(&available, command, env).is_some()
            }),
            probe_version,
            system_directory: Box::new(str::to_owned),
        }
    }
}

/// An environment value JavaScript would treat as set.
fn non_empty(env: &HashMap<String, String>, key: &str) -> Option<String> {
    env.get(key).filter(|value| !value.is_empty()).cloned()
}

fn read_directory_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect(),
        Err(_) => Vec::new(),
    };
    // Node's readdir is sorted; Rust's follows the disk.
    names.sort();
    names
}

fn tool_box_key(entry: &str) -> (usize, String) {
    (entry.len(), entry.to_lowercase())
}

/// `resolveEditorCommand` (lines 65-243). `platform` is the NodeJS platform
/// string; path joining mirrors `Path.join` for the active platform shape
/// by using segment joins on the candidate strings.
pub async fn resolve_editor_command(
    editor: &Editor,
    env: &HashMap<String, String>,
    platform: &str,
    seams: &EditorResolutionSeams,
) -> Option<(String, Vec<String>)> {
    let commands = editor.commands.as_ref()?;
    let base_args = editor.base_args.clone();
    // Prefer Zed's macOS bundle because OpenZFS also installs a zed executable.
    let prefer_bundle = platform == "darwin" && editor.id == "zed";
    let prefer_zeditor = platform == "linux" && editor.id == "zed";
    let probe_cursor = editor.id == "cursor" && platform != "win32";

    if platform == "win32" && editor.id == "zed" {
        let is_stable = |resolved: &str| !is_prerelease_zed_path(resolved);
        let mut first_command: Option<String> = None;
        for command in commands {
            let matches = (seams.resolve_command_paths)(command, env, &is_stable);
            if let Some(stable) = matches.iter().find(|m| is_stable(m)) {
                let is_first =
                    first_command.is_none() && matches.first().is_some_and(|m| m == stable);
                return Some((
                    if is_first {
                        command.clone()
                    } else {
                        stable.clone()
                    },
                    base_args,
                ));
            }
            if first_command.is_none() && !matches.is_empty() {
                first_command = Some(command.clone());
            }
        }
        if let Some(first) = first_command {
            return Some((first, base_args));
        }
    } else if !prefer_bundle && !prefer_zeditor && !probe_cursor {
        for command in commands {
            if (seams.is_command_available)(command, env) {
                return Some((command.clone(), base_args));
            }
        }
    }

    let home = non_empty(env, "HOME");
    let names: Vec<String> = INSTALL_NAMES
        .iter()
        .find(|(id, _)| *id == editor.id)
        .map(|(_, list)| list.iter().map(|s| (*s).to_owned()).collect())
        .unwrap_or_else(|| vec![editor.label.clone()]);
    let command = commands.first().cloned()?;
    let jetbrains = editor.launch_style == "line-column";
    let mut candidates: Vec<String> = if probe_cursor {
        commands.clone()
    } else {
        Vec::new()
    };

    // (dir, suffix) for the Toolbox scripts block appended after canonical candidates.
    let mut toolbox: Option<(PathBuf, String)> = None;

    if platform == "darwin" {
        let mut roots: Vec<PathBuf> = Vec::new();
        if let Some(home) = &home {
            roots.push(join_path(&[home, "Applications"]));
        }
        roots.push(PathBuf::from((seams.system_directory)("/Applications")));
        for root in &roots {
            let entries = read_directory_names(root);
            let mut bundles: Vec<String> = names.iter().map(|n| format!("{n}.app")).collect();
            let mut seen: HashSet<String> = bundles.iter().cloned().collect();
            for entry in &entries {
                if names
                    .iter()
                    .any(|name| entry == &format!("{name}.app") || is_versioned_bundle(entry, name))
                    && seen.insert(entry.clone())
                {
                    bundles.push(entry.clone());
                }
            }
            for bundle in &bundles {
                let contents = join_path(&[root.to_string_lossy().as_ref(), bundle, "Contents"]);
                if jetbrains || editor.id == "zed" {
                    let leaf = if editor.id == "zed" {
                        "cli".to_owned()
                    } else {
                        command.clone()
                    };
                    candidates.push(join_str(&[
                        contents.to_string_lossy().as_ref(),
                        "MacOS",
                        &leaf,
                    ]));
                } else {
                    candidates.push(join_str(&[
                        contents.to_string_lossy().as_ref(),
                        "Resources/app/bin",
                        &command,
                    ]));
                    candidates.push(join_str(&[
                        contents.to_string_lossy().as_ref(),
                        "Resources/app/bin",
                        "code",
                    ]));
                }
            }
        }
        if home.is_some() && jetbrains {
            let dir = join_path(&[
                home.as_deref().unwrap_or(""),
                "Library/Application Support/JetBrains/Toolbox/scripts",
            ]);
            toolbox = Some((dir.clone(), String::new()));
            candidates.push(join_str(&[dir.to_string_lossy().as_ref(), &command]));
        }
    } else if platform == "win32" {
        let mut roots: Vec<PathBuf> = Vec::new();
        if let Some(local) = non_empty(env, "LOCALAPPDATA") {
            roots.push(join_path(&[&local, "Programs"]));
        }
        for key in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
            if let Some(root) = non_empty(env, key) {
                roots.push(PathBuf::from(root));
            }
        }
        if jetbrains {
            if let Some(local) = non_empty(env, "LOCALAPPDATA") {
                let dir = join_path(&[&local, "JetBrains/Toolbox/scripts"]);
                toolbox = Some((dir.clone(), ".cmd".to_owned()));
                candidates.push(join_str(&[
                    dir.to_string_lossy().as_ref(),
                    &format!("{command}.cmd"),
                ]));
            }
            for root in &roots {
                for directory in [
                    root.clone(),
                    join_path(&[root.to_string_lossy().as_ref(), "JetBrains"]),
                ] {
                    let entries = read_directory_names(&directory);
                    for entry in &entries {
                        if names
                            .iter()
                            .any(|name| entry == name || entry.starts_with(&format!("{name} ")))
                        {
                            candidates.push(join_str(&[
                                directory.to_string_lossy().as_ref(),
                                entry,
                                "bin",
                                &format!("{command}64.exe"),
                            ]));
                            candidates.push(join_str(&[
                                directory.to_string_lossy().as_ref(),
                                entry,
                                "bin",
                                &format!("{command}.exe"),
                            ]));
                        }
                    }
                }
            }
        } else {
            let name = if editor.id == "vscode" {
                "Microsoft VS Code"
            } else if editor.id == "vscode-insiders" {
                "Microsoft VS Code Insiders"
            } else {
                editor.label.as_str()
            };
            for root in &roots {
                let root_str = root.to_string_lossy().into_owned();
                for directory in ["resources/app/bin", "bin"] {
                    for leaf in [format!("{command}.cmd"), "code.cmd".to_owned()] {
                        candidates.push(join_str(&[&root_str, name, directory, &leaf]));
                    }
                }
                if editor.id == "zed" {
                    candidates.push(join_str(&[&root_str, name, "bin", "zed.exe"]));
                    candidates.push(join_str(&[&root_str, name, "zed.exe"]));
                }
            }
        }
    } else if platform == "linux" {
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Some(home) = &home {
            dirs.push(join_path(&[home, ".local/bin"]));
        }
        for dir in ["/usr/local/bin", "/usr/bin", "/snap/bin"] {
            dirs.push(PathBuf::from((seams.system_directory)(dir)));
        }
        let data_home = non_empty(env, "XDG_DATA_HOME").or_else(|| {
            home.as_ref().map(|h| {
                join_path(&[h, ".local/share"])
                    .to_string_lossy()
                    .into_owned()
            })
        });
        if jetbrains && data_home.is_some() {
            let dir = join_path(&[
                data_home.as_deref().unwrap_or(""),
                "JetBrains/Toolbox/scripts",
            ]);
            toolbox = Some((dir.clone(), String::new()));
            dirs.push(dir);
        }
        if prefer_zeditor {
            // Linux packages use zeditor because OpenZFS owns the zed command.
            for name in ["zeditor", "zed"] {
                candidates.push(name.to_owned());
                for dir in &dirs {
                    candidates.push(join_str(&[dir.to_string_lossy().as_ref(), name]));
                }
            }
        } else {
            for dir in &dirs {
                for name in commands {
                    candidates.push(join_str(&[dir.to_string_lossy().as_ref(), name]));
                }
            }
        }
    }

    if prefer_bundle {
        candidates.extend(commands.iter().cloned());
    }
    if let Some((dir, suffix)) = &toolbox {
        // Toolbox names a launch script `idea1`, `idea2`, ... while `idea` is taken, and keeps that
        // name after the other install is removed. Try these only after every canonical candidate.
        let entries = read_directory_names(dir);
        let mut numbered: Vec<String> = entries
            .into_iter()
            .filter(|entry| {
                entry.starts_with(&command) && entry.ends_with(suffix.as_str()) && {
                    let middle = &entry[command.len()..entry.len() - suffix.len()];
                    !middle.is_empty() && middle.chars().all(|c| c.is_ascii_digit())
                }
            })
            .collect();
        numbered.sort_by(|a, b| {
            let ka = tool_box_key(a);
            let kb = tool_box_key(b);
            ka.0.cmp(&kb.0).then_with(|| icu_compare(&ka.1, &kb.1))
        });
        for entry in numbered {
            candidates.push(join_str(&[dir.to_string_lossy().as_ref(), &entry]));
        }
    }

    let probe_zed = editor.id == "zed" && platform != "win32";
    let mut rejected: HashSet<String> = HashSet::new();
    for candidate in &candidates {
        // An earlier PATH entry can hold OpenZFS zed or the Cursor Agent CLI's cursor script.
        let matches: Vec<String> = if (probe_zed || probe_cursor) && candidate == &command {
            (seams.resolve_command_paths)(candidate, env, &|_| false)
        } else {
            match (seams.resolve_command_path)(candidate, env) {
                Some(resolved) => vec![resolved],
                None => vec![],
            }
        };
        for resolved in &matches {
            if rejected.contains(resolved) {
                continue;
            }
            let probed = probe_cursor || (probe_zed && basename(candidate) == "zed");
            if probed && !is_editor_command(resolved, probe_zed, &*seams.probe_version).await {
                rejected.insert(resolved.clone());
                continue;
            }
            let resolved_args =
                if editor.id == "kiro" && (platform == "darwin" || platform == "win32") {
                    Vec::new()
                } else {
                    base_args.clone()
                };
            let chosen = if matches.first().is_some_and(|m| m == resolved) {
                candidate.clone()
            } else {
                resolved.clone()
            };
            return Some((chosen, resolved_args));
        }
    }
    None
}

fn icu_compare(a: &str, b: &str) -> std::cmp::Ordering {
    match Collator::try_new(Default::default(), Default::default()) {
        Ok(collator) => collator.compare(a, b),
        Err(_) => a.cmp(b),
    }
}

fn basename(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

fn join_path(parts: &[&str]) -> PathBuf {
    let mut out = PathBuf::new();
    for part in parts {
        if part.is_empty() {
            continue;
        }
        // `path.join` turns every separator into the host's.
        out.extend(Path::new(part).components());
    }
    out
}

fn join_str(parts: &[&str]) -> String {
    join_path(parts).to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    fn seams(
        single: impl Fn(&str, &HashMap<String, String>) -> Option<String> + Send + Sync + 'static,
        multi: impl Fn(&str, &HashMap<String, String>, &dyn Fn(&str) -> bool) -> Vec<String>
        + Send
        + Sync
        + 'static,
        available: impl Fn(&str, &HashMap<String, String>) -> bool + Send + Sync + 'static,
    ) -> EditorResolutionSeams {
        EditorResolutionSeams {
            resolve_command_path: Box::new(single),
            resolve_command_paths: Box::new(multi),
            is_command_available: Box::new(available),
            probe_version: Box::new(|_| Box::pin(std::future::ready(None))),
            system_directory: Box::new(str::to_owned),
        }
    }

    fn editor(id: &str) -> Editor {
        Editor {
            id: id.into(),
            label: id.into(),
            commands: Some(vec![id.into()]),
            base_args: Vec::new(),
            launch_style: "direct-path",
        }
    }

    #[test]
    fn prerelease_zed_path_uses_nearest_zed_folder() {
        assert!(is_prerelease_zed_path(
            r"C:\Users\zedpreview\AppData\Local\Zed Nightly\bin\zed.exe"
        ));
        assert!(is_prerelease_zed_path("/opt/Zed Preview/bin/zed"));
        // The nearest zed folder here is `zedpreview` itself, which contains
        // "preview" — the TS helper returns true for this path too.
        assert!(is_prerelease_zed_path(
            r"C:\Users\zedpreview\tools\code.exe"
        ));
        assert!(!is_prerelease_zed_path("/opt/Zed/bin/zed"));
        assert!(!is_prerelease_zed_path("zed-nightly"));
    }

    #[test]
    fn versioned_bundle_rules() {
        assert!(is_versioned_bundle(
            "Visual Studio Code 1.85.app",
            "Visual Studio Code"
        ));
        assert!(is_versioned_bundle(
            "IntelliJ IDEA 2024.1.app",
            "IntelliJ IDEA"
        ));
        assert!(!is_versioned_bundle(
            "Visual Studio Code - Insiders.app",
            "Visual Studio Code"
        ));
        assert!(!is_versioned_bundle(
            "Visual Studio Code.app",
            "Visual Studio Code"
        ));
        assert!(!is_versioned_bundle(
            "Visual Studio Code 1.85.zip",
            "Visual Studio Code"
        ));
        assert!(!is_versioned_bundle(
            "Visual Studio Code x.app",
            "Visual Studio Code"
        ));
    }

    #[tokio::test]
    async fn resolve_null_commands_returns_none() {
        let mut ed = editor("file-manager");
        ed.commands = None;
        let env: HashMap<String, String> = HashMap::new();
        let s = seams(|_, _| None, |_, _, _| Vec::new(), |_, _| false);
        assert!(
            resolve_editor_command(&ed, &env, "linux", &s)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn resolve_uses_available_path_command_first() {
        // Non-cursor editors take the plain PATH-availability branch; cursor
        // on non-win32 is probed via candidates instead (probeCursor).
        let env: HashMap<String, String> = HashMap::new();
        let s = seams(|_, _| None, |_, _, _| Vec::new(), |cmd, _| cmd == "code");
        let mut ed = editor("vscode");
        ed.commands = Some(vec!["code".to_owned(), "code-alt".into()]);
        ed.base_args = vec!["--reuse-window".into()];
        ed.launch_style = "goto";
        let got = resolve_editor_command(&ed, &env, "linux", &s)
            .await
            .expect("resolved");
        assert_eq!(got, ("code".to_owned(), vec!["--reuse-window".to_owned()]));
    }

    #[tokio::test]
    async fn resolve_win32_zed_prefers_stable_behind_prerelease() {
        let env: HashMap<String, String> = HashMap::new();
        let s = seams(
            |_, _| None,
            |cmd, _, until| {
                let all = vec![
                    format!(r"C:\Tools\Zed Nightly\bin\{cmd}.exe"),
                    format!(r"C:\Tools\Zed\bin\{cmd}.exe"),
                ];
                let mut out = Vec::new();
                for item in all {
                    out.push(item.clone());
                    if until(&item) {
                        break;
                    }
                }
                out
            },
            |_, _| false,
        );
        let ed = editor("zed");
        let got = resolve_editor_command(&ed, &env, "win32", &s)
            .await
            .expect("resolved");
        assert_eq!(got.0, r"C:\Tools\Zed\bin\zed.exe");
    }

    #[test]
    fn toolbox_key_orders_by_length_then_name() {
        assert_eq!(tool_box_key("idea10").0, 6);
        assert!(tool_box_key("idea2").0 < tool_box_key("idea10").0);
        assert_eq!(tool_box_key("Idea2").1, "idea2");
    }
}
