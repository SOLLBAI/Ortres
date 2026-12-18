#![allow(dead_code)]

//! Command availability, Windows environment resolution, shell env application and PATH setup,
//! ported from `packages/shared/src/shell.ts` lines 1237–1390.

use std::collections::{HashMap, HashSet};

use super::{
    CommandAvailabilityOptions, WINDOWS_PATH_DELIMITER, WindowsEnvironmentProbeOptions,
    resolve_spawn_executable_with_node,
};

fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{0009}'..='\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

fn current_platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

/// `isCommandAvailable`.
pub fn is_command_available(command: &str, options: Option<&CommandAvailabilityOptions>) -> bool {
    let env = options
        .and_then(|options| options.env.clone())
        .unwrap_or_else(|| std::env::vars().collect());
    resolve_spawn_executable_with_node(command, current_platform(), &env).is_some()
}

/// `resolveKnownWindowsCliDirs`.
pub fn resolve_known_windows_cli_dirs(env: &HashMap<String, String>) -> Vec<String> {
    let non_empty = |key: &str| {
        env.get(key)
            .map(|value| js_trim(value).to_string())
            .filter(|value| !value.is_empty())
    };
    let app_data = non_empty("APPDATA");
    let local_app_data = non_empty("LOCALAPPDATA");
    let user_profile = non_empty("USERPROFILE");
    let mut dirs = Vec::new();
    if let Some(app_data) = app_data {
        dirs.push(format!("{app_data}\\npm"));
    }
    if let Some(local_app_data) = &local_app_data {
        dirs.push(format!("{local_app_data}\\Programs\\nodejs"));
        dirs.push(format!("{local_app_data}\\Volta\\bin"));
    }
    if let Some(local_app_data) = local_app_data {
        dirs.push(format!("{local_app_data}\\pnpm"));
    }
    if let Some(user_profile) = user_profile {
        dirs.push(format!("{user_profile}\\.local\\bin"));
        dirs.push(format!("{user_profile}\\.bun\\bin"));
        dirs.push(format!("{user_profile}\\scoop\\shims"));
    }
    dirs
}

/// `setWindowsPath`.
pub fn set_windows_path(env: &mut HashMap<String, String>, value: Option<&str>) {
    env.retain(|key, _| key.to_uppercase() != "PATH");
    if let Some(value) = value {
        env.insert("PATH".to_string(), value.to_string());
    }
}

/// `mergeWindowsEnv`.
pub fn merge_windows_env(
    current_env: &HashMap<String, String>,
    patch: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut next_env = current_env.clone();
    for (key, value) in patch {
        if key == "PATH" {
            set_windows_path(&mut next_env, Some(value));
        } else {
            next_env.insert(key.clone(), value.clone());
        }
    }
    next_env
}

fn read_env_path(env: &HashMap<String, String>) -> Option<String> {
    env.get("PATH")
        .or_else(|| env.get("Path"))
        .or_else(|| env.get("path"))
        .cloned()
}

fn trim_path_entry(entry: &str, platform: &str) -> String {
    if platform == "win32" {
        js_trim(entry).to_string()
    } else {
        entry.to_string()
    }
}

fn normalize_path_entry(entry: &str, platform: &str) -> String {
    if platform == "win32" {
        js_trim(entry).trim_matches('"').to_string()
    } else {
        entry.to_string()
    }
}

fn sanitize_path_entry(entry: &str, platform: &str) -> String {
    if platform == "win32" {
        entry.replace('"', "")
    } else {
        entry.to_string()
    }
}

/// `mergePathValues`.
pub fn merge_path_values(
    preferred_path: Option<&str>,
    inherited_path: Option<&str>,
    platform: &str,
) -> Option<String> {
    let delimiter = if platform == "win32" { ";" } else { ":" };
    let mut merged = Vec::new();
    let mut seen = HashSet::new();
    for raw_value in [preferred_path, inherited_path] {
        let Some(raw_value) = raw_value else {
            continue;
        };
        if raw_value.is_empty() {
            continue;
        }
        for entry in raw_value.split(delimiter) {
            let sanitized = sanitize_path_entry(&trim_path_entry(entry, platform), platform);
            if sanitized.is_empty() {
                continue;
            }
            let normalized = normalize_path_entry(&sanitized, platform);
            let normalized = if platform == "win32" {
                normalized.to_lowercase()
            } else {
                normalized
            };
            if normalized.is_empty() || seen.contains(&normalized) {
                continue;
            }
            seen.insert(normalized);
            merged.push(sanitized);
        }
    }
    if merged.is_empty() {
        None
    } else {
        Some(merged.join(delimiter))
    }
}

fn resolve_windows_environment_with<F, C>(
    env: &HashMap<String, String>,
    read_environment: F,
    command_available: C,
) -> HashMap<String, String>
where
    F: Fn(&[String], Option<&WindowsEnvironmentProbeOptions>) -> HashMap<String, String>,
    C: Fn(&str, Option<CommandAvailabilityOptions>) -> bool,
{
    let inherited_path = read_env_path(env);
    let shell_environment = read_environment(
        &["PATH".to_string()],
        Some(&WindowsEnvironmentProbeOptions {
            load_profile: Some(false),
        }),
    );
    let shell_path = shell_environment.get("PATH").cloned();
    let merged_path = merge_path_values(shell_path.as_deref(), inherited_path.as_deref(), "win32");
    let known_cli_path = resolve_known_windows_cli_dirs(env).join(WINDOWS_PATH_DELIMITER);
    let known_cli_path = (!known_cli_path.is_empty()).then_some(known_cli_path);
    let baseline_path =
        merge_path_values(merged_path.as_deref(), known_cli_path.as_deref(), "win32");
    let mut baseline_patch = HashMap::new();
    if let Some(baseline_path) = &baseline_path {
        baseline_patch.insert("PATH".to_string(), baseline_path.clone());
    }
    let baseline_env = merge_windows_env(env, &baseline_patch);
    if command_available(
        "node",
        Some(CommandAvailabilityOptions {
            env: Some(baseline_env),
            extend_env: None,
        }),
    ) {
        return baseline_patch;
    }

    let profiled_environment = read_environment(
        &[
            "PATH".to_string(),
            "FNM_DIR".to_string(),
            "FNM_MULTISHELL_PATH".to_string(),
        ],
        Some(&WindowsEnvironmentProbeOptions {
            load_profile: Some(true),
        }),
    );
    let profiled_path = merge_path_values(
        profiled_environment.get("PATH").map(String::as_str),
        baseline_path.as_deref(),
        "win32",
    );
    let mut profiled_patch = HashMap::new();
    if let Some(profiled_path) = profiled_path {
        profiled_patch.insert("PATH".to_string(), profiled_path);
    }
    if let Some(fnm_dir) = profiled_environment.get("FNM_DIR")
        && !fnm_dir.is_empty()
    {
        profiled_patch.insert("FNM_DIR".to_string(), fnm_dir.clone());
    }
    if let Some(multishell_path) = profiled_environment.get("FNM_MULTISHELL_PATH")
        && !multishell_path.is_empty()
    {
        profiled_patch.insert("FNM_MULTISHELL_PATH".to_string(), multishell_path.clone());
    }
    if profiled_patch.is_empty() {
        baseline_patch
    } else {
        baseline_patch.extend(profiled_patch);
        baseline_patch
    }
}

/// `resolveWindowsEnvironment`.
pub fn resolve_windows_environment<F, C>(
    env: &HashMap<String, String>,
    read_environment: F,
    command_available: C,
) -> HashMap<String, String>
where
    F: Fn(&[String], Option<&WindowsEnvironmentProbeOptions>) -> HashMap<String, String>,
    C: Fn(&str, Option<CommandAvailabilityOptions>) -> bool,
{
    resolve_windows_environment_with(env, read_environment, command_available)
}

/// `applyShellEnvironment`.
pub fn apply_shell_environment(
    env: &mut HashMap<String, String>,
    patch: &HashMap<String, Option<String>>,
    platform: &str,
) {
    for (key, value) in patch {
        if key == "PATH" && platform == "win32" {
            set_windows_path(env, value.as_deref());
        } else if let Some(value) = value {
            env.insert(key.clone(), value.clone());
        } else {
            env.remove(key);
        }
    }
}

/// `PathSetupInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathSetupInput {
    pub directory: String,
    pub home: String,
    pub shell: Option<String>,
    pub platform: String,
    pub config_home: Option<String>,
    pub zdotdir: Option<String>,
}

fn is_safe_path(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'/' | b'-'))
}

/// `pathSetup`; returns `(file, line)`.
pub fn path_setup(input: &PathSetupInput) -> Option<(String, String)> {
    if input.platform == "win32" || !input.directory.starts_with('/') {
        return None;
    }
    let home_prefix = format!("{}/", input.home);
    let under_home = input.directory.starts_with(&home_prefix);
    let rest = if under_home {
        input.directory[input.home.len()..].to_string()
    } else {
        input.directory.clone()
    };
    if !is_safe_path(&rest) {
        return None;
    }
    let directory = if under_home {
        format!("$HOME{rest}")
    } else {
        rest
    };
    let shell = input
        .shell
        .as_deref()
        .and_then(|shell| shell.split('/').next_back());
    let read_from = |value: Option<&str>, fallback: &str| -> Option<String> {
        match value {
            Some(value) if !value.is_empty() => {
                if value.starts_with('/') && is_safe_path(value) {
                    Some(value.to_string())
                } else {
                    None
                }
            }
            _ => Some(fallback.to_string()),
        }
    };
    if shell == Some("fish") {
        let config_home = read_from(input.config_home.as_deref(), "~/.config")?;
        return Some((
            format!("{config_home}/fish/config.fish"),
            format!("fish_add_path --append --path {directory}"),
        ));
    }
    let zdotdir = read_from(input.zdotdir.as_deref(), "~");
    let file = if shell == Some("zsh") {
        zdotdir.map(|zdotdir| format!("{zdotdir}/.zshrc"))
    } else if shell == Some("bash") && input.platform != "darwin" {
        Some("~/.bashrc".to_string())
    } else {
        None
    };
    file.map(|file| (file, format!("export PATH=\"$PATH:{directory}\"")))
}

/// `pathSetupCommand`.
pub fn path_setup_command(input: &PathSetupInput) -> Option<String> {
    let (file, line) = path_setup(input)?;
    let append = format!("printf '\\n%s\\n' '{line}' >> {file}");
    if file.ends_with(".fish") {
        let directory = match file.rfind('/') {
            Some(index) => &file[..index],
            None => "",
        };
        Some(format!("mkdir -p {directory} && {append}"))
    } else {
        Some(append)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    fn env_map(entries: &[(&str, &str)]) -> HashMap<String, String> {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    fn patch(entries: &[(&str, Option<&str>)]) -> HashMap<String, Option<String>> {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_string(), value.map(str::to_string)))
            .collect()
    }

    #[test]
    fn resolve_windows_environment_uses_known_cli_dirs_as_fallback() {
        let reads = Arc::new(Mutex::new(Vec::new()));
        let reads_clone = Arc::clone(&reads);
        let commands = Arc::new(Mutex::new(Vec::new()));
        let commands_clone = Arc::clone(&commands);
        let patch = resolve_windows_environment(
            &env_map(&[
                ("PATH", "C:\\Windows\\System32"),
                ("APPDATA", "C:\\Users\\testuser\\AppData\\Roaming"),
                ("LOCALAPPDATA", "C:\\Users\\testuser\\AppData\\Local"),
                ("USERPROFILE", "C:\\Users\\testuser"),
            ]),
            move |names, options| {
                reads_clone.lock().unwrap().push((
                    names.to_vec(),
                    options.and_then(|options| options.load_profile),
                ));
                if options.and_then(|options| options.load_profile) == Some(true) {
                    env_map(&[("PATH", "C:\\Profile\\Bin")])
                } else {
                    env_map(&[("PATH", "C:\\Shell\\Bin;C:\\Windows\\System32")])
                }
            },
            move |command, options| {
                commands_clone
                    .lock()
                    .unwrap()
                    .push((command.to_string(), options.and_then(|options| options.env)));
                true
            },
        );
        assert_eq!(
            patch,
            env_map(&[(
                "PATH",
                "C:\\Shell\\Bin;C:\\Windows\\System32;C:\\Users\\testuser\\AppData\\Roaming\\npm;C:\\Users\\testuser\\AppData\\Local\\Programs\\nodejs;C:\\Users\\testuser\\AppData\\Local\\Volta\\bin;C:\\Users\\testuser\\AppData\\Local\\pnpm;C:\\Users\\testuser\\.local\\bin;C:\\Users\\testuser\\.bun\\bin;C:\\Users\\testuser\\scoop\\shims"
            )])
        );
        assert_eq!(reads.lock().unwrap().len(), 1);
        assert_eq!(reads.lock().unwrap()[0], (strings(&["PATH"]), Some(false)));
        assert_eq!(commands.lock().unwrap().len(), 1);
        assert_eq!(commands.lock().unwrap()[0].0, "node");
        assert!(commands.lock().unwrap()[0].1.is_some());
    }

    #[test]
    fn resolve_windows_environment_probes_node_with_one_path_key() {
        let probed = Arc::new(Mutex::new(Vec::new()));
        let probed_clone = Arc::clone(&probed);
        let patch = resolve_windows_environment(
            &env_map(&[("Path", "C:\\Stale"), ("PATH", "C:\\Windows\\System32")]),
            |_, options| {
                if options.and_then(|options| options.load_profile) == Some(true) {
                    HashMap::new()
                } else {
                    env_map(&[("PATH", "C:\\Shell\\Bin")])
                }
            },
            move |_command, options| {
                probed_clone
                    .lock()
                    .unwrap()
                    .push(options.and_then(|options| options.env));
                true
            },
        );
        assert_eq!(
            patch,
            env_map(&[("PATH", "C:\\Shell\\Bin;C:\\Windows\\System32")])
        );
        let probed = probed.lock().unwrap();
        let path_entries: Vec<(&String, &String)> = probed[0]
            .as_ref()
            .expect("env")
            .iter()
            .filter(|(key, _)| key.to_uppercase() == "PATH")
            .collect();
        assert_eq!(
            path_entries,
            vec![(
                &"PATH".to_string(),
                &"C:\\Shell\\Bin;C:\\Windows\\System32".to_string()
            )]
        );
    }

    #[test]
    fn resolve_windows_environment_loads_profile_when_baseline_cannot_resolve_node() {
        let reads = Arc::new(Mutex::new(Vec::new()));
        let reads_clone = Arc::clone(&reads);
        let commands = Arc::new(Mutex::new(0usize));
        let commands_clone = Arc::clone(&commands);
        let patch = resolve_windows_environment(
            &env_map(&[
                ("PATH", "C:\\Windows\\System32"),
                ("APPDATA", "C:\\Users\\testuser\\AppData\\Roaming"),
                ("LOCALAPPDATA", "C:\\Users\\testuser\\AppData\\Local"),
                ("USERPROFILE", "C:\\Users\\testuser"),
            ]),
            move |names, options| {
                reads_clone.lock().unwrap().push((
                    names.to_vec(),
                    options.and_then(|options| options.load_profile),
                ));
                if options.and_then(|options| options.load_profile) == Some(true) {
                    env_map(&[
                        ("PATH", "C:\\Profile\\Node;C:\\Windows\\System32"),
                        ("FNM_DIR", "C:\\Users\\testuser\\AppData\\Roaming\\fnm"),
                        (
                            "FNM_MULTISHELL_PATH",
                            "C:\\Users\\testuser\\AppData\\Local\\fnm_multishells\\123",
                        ),
                    ])
                } else {
                    env_map(&[("PATH", "C:\\Shell\\Bin;C:\\Windows\\System32")])
                }
            },
            move |_command, _options| {
                *commands_clone.lock().unwrap() += 1;
                false
            },
        );
        assert_eq!(
            patch,
            env_map(&[
                (
                    "PATH",
                    "C:\\Profile\\Node;C:\\Windows\\System32;C:\\Shell\\Bin;C:\\Users\\testuser\\AppData\\Roaming\\npm;C:\\Users\\testuser\\AppData\\Local\\Programs\\nodejs;C:\\Users\\testuser\\AppData\\Local\\Volta\\bin;C:\\Users\\testuser\\AppData\\Local\\pnpm;C:\\Users\\testuser\\.local\\bin;C:\\Users\\testuser\\.bun\\bin;C:\\Users\\testuser\\scoop\\shims"
                ),
                ("FNM_DIR", "C:\\Users\\testuser\\AppData\\Roaming\\fnm"),
                (
                    "FNM_MULTISHELL_PATH",
                    "C:\\Users\\testuser\\AppData\\Local\\fnm_multishells\\123"
                ),
            ])
        );
        assert_eq!(
            *reads.lock().unwrap(),
            vec![
                (strings(&["PATH"]), Some(false)),
                (
                    strings(&["PATH", "FNM_DIR", "FNM_MULTISHELL_PATH"]),
                    Some(true)
                ),
            ]
        );
        assert_eq!(*commands.lock().unwrap(), 1);
    }

    #[test]
    fn resolve_windows_environment_keeps_baseline_when_profiled_probe_cannot_resolve_node() {
        let reads = Arc::new(Mutex::new(0usize));
        let reads_clone = Arc::clone(&reads);
        let commands = Arc::new(Mutex::new(0usize));
        let commands_clone = Arc::clone(&commands);
        let patch = resolve_windows_environment(
            &env_map(&[
                ("PATH", "C:\\Windows\\System32"),
                ("APPDATA", "C:\\Users\\testuser\\AppData\\Roaming"),
                ("USERPROFILE", "C:\\Users\\testuser"),
            ]),
            move |_names, options| {
                *reads_clone.lock().unwrap() += 1;
                if options.and_then(|options| options.load_profile) == Some(true) {
                    env_map(&[("FNM_DIR", "C:\\Users\\testuser\\AppData\\Roaming\\fnm")])
                } else {
                    HashMap::new()
                }
            },
            move |_command, _options| {
                *commands_clone.lock().unwrap() += 1;
                false
            },
        );
        assert_eq!(
            patch,
            env_map(&[
                (
                    "PATH",
                    "C:\\Windows\\System32;C:\\Users\\testuser\\AppData\\Roaming\\npm;C:\\Users\\testuser\\.local\\bin;C:\\Users\\testuser\\.bun\\bin;C:\\Users\\testuser\\scoop\\shims"
                ),
                ("FNM_DIR", "C:\\Users\\testuser\\AppData\\Roaming\\fnm"),
            ])
        );
        assert_eq!(*reads.lock().unwrap(), 2);
        assert_eq!(*commands.lock().unwrap(), 1);
    }

    #[test]
    fn applies_shell_updates_with_win32_path_semantics() {
        let mut env = env_map(&[
            ("Path", "C:\\stale"),
            ("FNM_DIR", "stale"),
            ("__MISE_DIFF", "stale"),
            ("UNRELATED", "keep"),
        ]);
        apply_shell_environment(
            &mut env,
            &patch(&[
                ("PATH", Some("C:\\fresh")),
                ("FNM_DIR", None),
                ("__MISE_DIFF", None),
                ("SSH_AUTH_SOCK", Some("/current.sock")),
            ]),
            "win32",
        );
        assert_eq!(
            env,
            env_map(&[
                ("PATH", "C:\\fresh"),
                ("SSH_AUTH_SOCK", "/current.sock"),
                ("UNRELATED", "keep"),
            ])
        );
        env.insert("Path".to_string(), "C:\\stale".to_string());
        env.insert("path".to_string(), "C:\\other".to_string());
        apply_shell_environment(
            &mut env,
            &patch(&[("PATH", None), ("SSH_AUTH_SOCK", None)]),
            "win32",
        );
        assert_eq!(env, env_map(&[("UNRELATED", "keep")]));
    }

    #[test]
    fn applies_shell_updates_with_linux_path_semantics() {
        let mut env = env_map(&[
            ("Path", "C:\\stale"),
            ("FNM_DIR", "stale"),
            ("__MISE_DIFF", "stale"),
            ("UNRELATED", "keep"),
        ]);
        apply_shell_environment(
            &mut env,
            &patch(&[
                ("PATH", Some("C:\\fresh")),
                ("FNM_DIR", None),
                ("__MISE_DIFF", None),
                ("SSH_AUTH_SOCK", Some("/current.sock")),
            ]),
            "linux",
        );
        assert_eq!(
            env,
            env_map(&[
                ("PATH", "C:\\fresh"),
                ("Path", "C:\\stale"),
                ("SSH_AUTH_SOCK", "/current.sock"),
                ("UNRELATED", "keep"),
            ])
        );
        env.insert("Path".to_string(), "C:\\stale".to_string());
        env.insert("path".to_string(), "C:\\other".to_string());
        apply_shell_environment(
            &mut env,
            &patch(&[("PATH", None), ("SSH_AUTH_SOCK", None)]),
            "linux",
        );
        assert_eq!(
            env,
            env_map(&[
                ("Path", "C:\\stale"),
                ("path", "C:\\other"),
                ("UNRELATED", "keep"),
            ])
        );
    }

    #[test]
    fn applies_shell_updates_with_darwin_path_semantics() {
        let mut env = env_map(&[
            ("Path", "C:\\stale"),
            ("FNM_DIR", "stale"),
            ("__MISE_DIFF", "stale"),
            ("UNRELATED", "keep"),
        ]);
        apply_shell_environment(
            &mut env,
            &patch(&[
                ("PATH", Some("C:\\fresh")),
                ("FNM_DIR", None),
                ("__MISE_DIFF", None),
                ("SSH_AUTH_SOCK", Some("/current.sock")),
            ]),
            "darwin",
        );
        assert_eq!(
            env,
            env_map(&[
                ("PATH", "C:\\fresh"),
                ("Path", "C:\\stale"),
                ("SSH_AUTH_SOCK", "/current.sock"),
                ("UNRELATED", "keep"),
            ])
        );
        env.insert("Path".to_string(), "C:\\stale".to_string());
        env.insert("path".to_string(), "C:\\other".to_string());
        apply_shell_environment(
            &mut env,
            &patch(&[("PATH", None), ("SSH_AUTH_SOCK", None)]),
            "darwin",
        );
        assert_eq!(
            env,
            env_map(&[
                ("Path", "C:\\stale"),
                ("path", "C:\\other"),
                ("UNRELATED", "keep"),
            ])
        );
    }

    fn path_input(directory: &str, shell: &str, platform: &str) -> PathSetupInput {
        PathSetupInput {
            directory: directory.to_string(),
            home: "/Users/theo".to_string(),
            shell: Some(shell.to_string()),
            platform: platform.to_string(),
            config_home: None,
            zdotdir: None,
        }
    }

    #[test]
    fn path_setup_command_bash_linux() {
        assert_eq!(
            path_setup_command(&path_input("/home/theo/.local/bin", "/bin/bash", "linux"))
                .as_deref(),
            Some(r#"printf '\n%s\n' 'export PATH="$PATH:/home/theo/.local/bin"' >> ~/.bashrc"#)
        );
    }

    #[test]
    fn path_setup_command_fish_linux() {
        assert_eq!(
            path_setup_command(&path_input(
                "/Users/theo/.local/bin",
                "/usr/bin/fish",
                "linux"
            ))
            .as_deref(),
            Some(
                r#"mkdir -p ~/.config/fish && printf '\n%s\n' 'fish_add_path --append --path $HOME/.local/bin' >> ~/.config/fish/config.fish"#
            )
        );
    }

    #[test]
    fn path_setup_command_zsh_linux() {
        assert_eq!(
            path_setup_command(&path_input("/opt/t3/bin", "/bin/zsh", "linux")).as_deref(),
            Some(r#"printf '\n%s\n' 'export PATH="$PATH:/opt/t3/bin"' >> ~/.zshrc"#)
        );
    }

    #[test]
    fn path_setup_command_tcsh_darwin_is_none() {
        assert_eq!(
            path_setup_command(&path_input("/Users/theo/.local/bin", "/bin/tcsh", "darwin")),
            None
        );
    }

    #[test]
    fn path_setup_command_bash_darwin_is_none() {
        assert_eq!(
            path_setup_command(&path_input("/Users/theo/.local/bin", "/bin/bash", "darwin")),
            None
        );
    }

    #[test]
    fn path_setup_command_windows_is_none() {
        assert_eq!(
            path_setup_command(&path_input("C:\\Users\\theo\\.local\\bin", "pwsh", "win32")),
            None
        );
    }

    #[test]
    fn path_setup_command_unsafe_quote_path_is_none() {
        assert_eq!(
            path_setup_command(&path_input("/Users/theo/it's here", "/bin/zsh", "darwin")),
            None
        );
    }

    #[test]
    fn path_setup_command_unsafe_dollar_path_is_none() {
        assert_eq!(
            path_setup_command(&path_input("/opt/a$PWD/bin", "/bin/zsh", "linux")),
            None
        );
    }

    #[test]
    fn path_setup_command_relative_path_is_none() {
        assert_eq!(
            path_setup_command(&path_input("bin", "/bin/zsh", "linux")),
            None
        );
    }

    #[test]
    fn path_setup_writes_fish_and_zsh_startup_files_under_config_home_or_zdotdir() {
        let setup = PathSetupInput {
            directory: "/opt/t3/bin".to_string(),
            home: "/home/theo".to_string(),
            shell: Some("/usr/bin/fish".to_string()),
            platform: "linux".to_string(),
            config_home: Some("/home/theo/cfg".to_string()),
            zdotdir: None,
        };
        assert_eq!(
            path_setup(&setup).map(|(file, _)| file),
            Some("/home/theo/cfg/fish/config.fish".to_string())
        );
        let mut without_config_home = setup.clone();
        without_config_home.config_home = None;
        assert_eq!(
            path_setup(&without_config_home).map(|(file, _)| file),
            Some("~/.config/fish/config.fish".to_string())
        );
        let zsh = PathSetupInput {
            shell: Some("/bin/zsh".to_string()),
            platform: "darwin".to_string(),
            zdotdir: Some("/Users/theo/.zsh".to_string()),
            config_home: None,
            ..setup.clone()
        };
        assert_eq!(
            path_setup(&zsh).map(|(file, _)| file),
            Some("/Users/theo/.zsh/.zshrc".to_string())
        );
        let unsafe_zdotdir = PathSetupInput {
            zdotdir: Some("/Users/theo/my zsh".to_string()),
            ..zsh.clone()
        };
        assert_eq!(path_setup(&unsafe_zdotdir), None);
        let unsafe_config_home = PathSetupInput {
            config_home: Some("/home/theo/my cfg".to_string()),
            ..setup
        };
        assert_eq!(path_setup(&unsafe_config_home), None);
    }
}
