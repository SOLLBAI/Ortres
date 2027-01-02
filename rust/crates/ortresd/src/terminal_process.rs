#![allow(dead_code)]
//! Terminal spawn environment and subprocess detection, ported from
//! `apps/server/src/terminal/Manager.ts`. `normalize_child_command_name` and
//! `truncate_terminal_wire_label` are private copies from S37 (#1141), which is not merged yet.

use std::collections::{HashMap, HashSet};

pub const AGENT_THREAD_ENV: &str = "ORTRES_THREAD_ID";
pub const MAX_SUBPROCESS_POLL_INTERVAL_MS: u64 = 60_000;

const MAX_TERMINAL_LABEL_LENGTH: usize = 128;

/// JavaScript's `\s` and `String.prototype.trim` set (copied from `file_search.rs`).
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

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

/// `truncateTerminalWireLabel`: at most 128 UTF-16 code units, whole chars only.
fn truncate_terminal_wire_label(value: &str) -> String {
    let mut units = 0;
    let mut end = value.len();
    for (index, c) in value.char_indices() {
        units += c.len_utf16();
        if units > MAX_TERMINAL_LABEL_LENGTH {
            end = index;
            break;
        }
    }
    value[..end].to_string()
}

/// `normalizeChildCommandName` (private copy from S37 #1141).
fn normalize_child_command_name(raw: &str, windows: bool) -> Option<String> {
    let mut trimmed = js_trim(raw);
    if trimmed.is_empty() {
        return None;
    }
    if (trimmed.starts_with('[') && trimmed.ends_with(']'))
        || (trimmed.starts_with('(') && trimmed.ends_with(')'))
    {
        trimmed = js_trim(&trimmed[1..trimmed.len() - 1]);
    }
    let base = js_trim(
        trimmed
            .split(|c: char| c == '/' || (windows && c == '\\'))
            .next_back()
            .unwrap_or(trimmed),
    );
    let base = match base
        .len()
        .checked_sub(4)
        .and_then(|at| base.split_at_checked(at))
    {
        Some((name, extension)) if windows && extension.eq_ignore_ascii_case(".exe") => name,
        _ => base,
    };
    if base.is_empty() {
        None
    } else {
        Some(base.to_string())
    }
}

/// `shouldExcludeTerminalEnvKey`.
pub fn should_exclude_env_key(key: &str) -> bool {
    let upper = key.to_uppercase();
    upper.starts_with("ORTRES_")
        || upper.starts_with("VITE_")
        || matches!(
            upper.as_str(),
            "PORT"
                | "ELECTRON_RENDERER_PORT"
                | "ELECTRON_RUN_AS_NODE"
                | "TMUX"
                | "TMUX_PANE"
                | "STY"
                | "WINDOW"
                | "ZELLIJ"
                | "ZELLIJ_SESSION_NAME"
                | "ZELLIJ_PANE_ID"
        )
}

fn join_home(home: &str, rest: &str, windows: bool) -> String {
    if windows {
        let home = home.replace('/', "\\");
        let rest = rest.replace('/', "\\");
        format!("{}\u{5c}{}", home.trim_end_matches('\\'), rest)
    } else {
        format!("{}/{}", home.trim_end_matches('/'), rest)
    }
}

/// `expandHomeVariable`; `windows` picks Node's `path.join` flavour.
pub fn expand_home_variable(name: &str, value: &str, home: &str, windows: bool) -> String {
    if !matches!(name, "CODEX_HOME" | "CLAUDE_CONFIG_DIR" | "GROK_HOME") {
        return value.to_string();
    }
    if value.is_empty() {
        return String::new();
    }
    if value == "~" {
        return home.to_string();
    }
    if let Some(rest) = value
        .strip_prefix("~/")
        .or_else(|| value.strip_prefix("~\\"))
    {
        return join_home(home, rest, windows);
    }
    value.to_string()
}

/// `stripAppImageRuntimeEnv`. The env is an ordered list, like a JS object's keys.
pub fn strip_app_image_runtime_env(env: Vec<(String, String)>) -> Vec<(String, String)> {
    let value_of = |env: &[(String, String)], key: &str| {
        env.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    };
    if value_of(&env, "APPIMAGE").is_none() && value_of(&env, "APPDIR").is_none() {
        return env;
    }
    let app_dir = value_of(&env, "APPDIR")
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_string();
    let mut scrubbed: Vec<(String, String)> = env
        .into_iter()
        .filter(|(key, _)| !matches!(key.as_str(), "APPIMAGE" | "APPDIR" | "ARGV0" | "OWD"))
        .collect();
    if !app_dir.is_empty() {
        for key in [
            "PATH",
            "LD_LIBRARY_PATH",
            "XDG_DATA_DIRS",
            "GSETTINGS_SCHEMA_DIR",
        ] {
            let Some(value) = value_of(&scrubbed, key) else {
                continue;
            };
            let segments: Vec<&str> = if key == "LD_LIBRARY_PATH" {
                value.split([':', ';']).collect()
            } else {
                value.split(':').collect()
            };
            let prefix = format!("{app_dir}/");
            let kept: Vec<&str> = segments
                .iter()
                .filter(|segment| **segment != app_dir && !segment.starts_with(&prefix))
                .copied()
                .collect();
            if kept.len() == segments.len() {
                continue;
            }
            if kept.is_empty() {
                scrubbed.retain(|(k, _)| k != key);
            } else {
                let joined = if kept.len() == 1 && kept[0].is_empty() {
                    ":".to_string()
                } else {
                    kept.join(":")
                };
                if let Some(slot) = scrubbed.iter_mut().find(|(k, _)| k == key) {
                    slot.1 = joined;
                }
            }
        }
    }
    scrubbed
}

fn set_env(env: &mut Vec<(String, String)>, key: &str, value: &str) {
    if let Some(slot) = env.iter_mut().find(|(k, _)| k == key) {
        slot.1 = value.to_string();
    } else {
        env.push((key.to_string(), value.to_string()));
    }
}

fn find_key_ignore_case(env: &[(String, String)], key: &str) -> Option<String> {
    let lowered = key.to_lowercase();
    env.iter()
        .find(|(k, _)| k.to_lowercase() == lowered)
        .map(|(k, _)| k.clone())
}

/// `launcherNpmPrefix`: npx exports the launching Node's own prefix as `npm_config_prefix`, which
/// makes nvm refuse to switch in terminals or sends global installs to that Node. Any other prefix
/// is the user's choice.
pub fn launcher_npm_prefix(base: &[(String, String)], windows: bool) -> Option<String> {
    if windows {
        return None;
    }
    let exec_path = base
        .iter()
        .find(|(key, _)| key == "npm_node_execpath")
        .map(|(_, value)| value.as_str())?;
    if exec_path.is_empty() {
        return None;
    }
    let prefix = exec_path.strip_suffix("/bin/node")?;
    // Homebrew's Node runs from <prefix>/Cellar/<formula>/<version>/bin/node.
    if let Some((before_cellar, cellar_tail)) = prefix.rsplit_once("/Cellar/")
        && cellar_tail.split('/').count() == 2
    {
        return Some(before_cellar.to_owned());
    }
    Some(prefix.to_owned())
}

/// `createTerminalSpawnEnv`. `version` is apps/server/package.json's `version`.
pub fn spawn_env(
    base: &[(String, String)],
    runtime: Option<&[(String, String)]>,
    windows: bool,
    home: &str,
    thread_id: &str,
    version: &str,
) -> Vec<(String, String)> {
    let npm_prefix = launcher_npm_prefix(base, windows);
    let mut spawn_env: Vec<(String, String)> = Vec::new();
    for (key, value) in base {
        if should_exclude_env_key(key) {
            continue;
        }
        if key == "npm_config_prefix" && npm_prefix.as_deref() == Some(value.as_str()) {
            continue;
        }
        if windows {
            let upper = key.to_uppercase();
            if upper == "TERM_PROGRAM" || upper == "TERM_PROGRAM_VERSION" {
                continue;
            }
        }
        spawn_env.push((key.clone(), value.clone()));
    }
    set_env(&mut spawn_env, "TERM_PROGRAM", "t3code");
    set_env(&mut spawn_env, "TERM_PROGRAM_VERSION", version);
    if let Some(runtime) = runtime {
        for (key, value) in runtime {
            let target = if windows {
                find_key_ignore_case(&spawn_env, key).unwrap_or_else(|| key.clone())
            } else {
                key.clone()
            };
            let name = if windows {
                key.to_uppercase()
            } else {
                key.clone()
            };
            let expanded = expand_home_variable(&name, value, home, windows);
            set_env(&mut spawn_env, &target, &expanded);
        }
    }
    set_env(&mut spawn_env, AGENT_THREAD_ENV, thread_id);
    let has_colorterm_value = spawn_env
        .iter()
        .any(|(k, v)| k == "COLORTERM" && !v.is_empty());
    let runtime_has_colorterm =
        runtime.is_some_and(|entries| entries.iter().any(|(k, _)| k == "COLORTERM"));
    if !has_colorterm_value && !runtime_has_colorterm {
        set_env(&mut spawn_env, "COLORTERM", "truecolor");
    }
    let fish_key = if windows {
        find_key_ignore_case(&spawn_env, "fish_features")
            .unwrap_or_else(|| "fish_features".to_string())
    } else {
        "fish_features".to_string()
    };
    let fish_value = spawn_env
        .iter()
        .find(|(k, _)| k == &fish_key)
        .map(|(_, v)| v.clone());
    if !fish_value
        .as_deref()
        .is_some_and(|v| v.contains("query-term"))
    {
        let next = match fish_value.as_deref() {
            Some(value) if !value.is_empty() => format!("{value},no-query-term"),
            _ => "no-query-term".to_string(),
        };
        set_env(&mut spawn_env, &fish_key, &next);
    }
    strip_app_image_runtime_env(spawn_env)
}

/// `subprocessSnapshotPollDelayMs`.
pub fn poll_delay_ms(poll_interval_ms: u64, failure_count: u32, query_elapsed_ms: u64) -> u64 {
    let factor = 2u64.checked_pow(failure_count).unwrap_or(u64::MAX);
    let backoff = poll_interval_ms.saturating_mul(factor);
    let idle = query_elapsed_ms.saturating_mul(4);
    backoff.max(idle).min(MAX_SUBPROCESS_POLL_INTERVAL_MS)
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProcessTable {
    /// Children in the order they were listed.
    pub children_by_parent: HashMap<u64, Vec<u64>>,
    pub command_by_id: HashMap<u64, String>,
}

/// `parsePosixProcessTable`.
pub fn parse_posix_process_table(stdout: &str) -> ProcessTable {
    let mut table = ProcessTable::default();
    for piece in stdout.split('\n') {
        let line = piece.strip_suffix('\r').unwrap_or(piece);
        let Some((pid, ppid, command)) = parse_posix_line(line) else {
            continue;
        };
        table
            .command_by_id
            .insert(pid, js_trim(&command).to_string());
        table.children_by_parent.entry(ppid).or_default().push(pid);
    }
    table
}

/// One `ps` line as `/^\s*(\d+)\s+(\d+)\s+(.+)$/` matches it, without regex.
fn parse_posix_line(line: &str) -> Option<(u64, u64, String)> {
    let chars: Vec<char> = line.chars().collect();
    let mut index = 0;
    while index < chars.len() && is_js_whitespace(chars[index]) {
        index += 1;
    }
    let pid = parse_digits(&chars, &mut index)?;
    if !skip_whitespace(&chars, &mut index) {
        return None;
    }
    let ppid = parse_digits(&chars, &mut index)?;
    let whitespace_start = index;
    if !skip_whitespace(&chars, &mut index) {
        return None;
    }
    let whitespace = &chars[whitespace_start..index];
    let rest = &chars[index..];
    let is_terminator = |c: char| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}');
    let command: String = if !rest.is_empty() && !rest.iter().any(|c| is_terminator(*c)) {
        rest.iter().collect()
    } else if rest.is_empty() && whitespace.len() >= 2 {
        whitespace[whitespace.len() - 1].to_string()
    } else {
        return None;
    };
    Some((pid, ppid, command))
}

fn parse_digits(chars: &[char], index: &mut usize) -> Option<u64> {
    let start = *index;
    let mut value: u64 = 0;
    while *index < chars.len() && chars[*index].is_ascii_digit() {
        value = value
            .checked_mul(10)?
            .checked_add(u64::from(chars[*index] as u8 - b'0'))?;
        *index += 1;
    }
    if *index == start {
        return None;
    }
    Some(value)
}

fn skip_whitespace(chars: &[char], index: &mut usize) -> bool {
    let start = *index;
    while *index < chars.len() && is_js_whitespace(chars[*index]) {
        *index += 1;
    }
    *index > start
}

/// `processTableSnapshotFromProcesses`: `(pid, ppid, name)` per process.
pub fn process_table_from_processes(processes: &[(u64, u64, String)]) -> ProcessTable {
    let mut table = ProcessTable::default();
    for (pid, ppid, name) in processes {
        table.command_by_id.insert(*pid, js_trim(name).to_string());
        table
            .children_by_parent
            .entry(*ppid)
            .or_default()
            .push(*pid);
    }
    table
}

const INTERACTIVE_SHELL_NAMES: &[&str] = &[
    "bash", "zsh", "fish", "sh", "dash", "ksh", "mksh", "tcsh", "csh", "nu",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectResult {
    pub has_running_subprocess: bool,
    pub child_command: Option<String>,
    pub process_ids: Vec<u64>,
}

/// `deriveSubprocessInspectResult`. `foreground_process_group`: `None` = Node's `undefined`,
/// `Some(None)` = Node's `null` (unknown), `Some(Some(pgid))` = known.
pub fn derive_subprocess_inspect_result(
    table: &ProcessTable,
    terminal_pid: u64,
    shell: Option<&str>,
    windows: bool,
    foreground_process_group: Option<Option<u64>>,
) -> InspectResult {
    let command_name = |pid: u64| {
        normalize_child_command_name(
            table.command_by_id.get(&pid).map_or("", String::as_str),
            windows,
        )
    };
    let shell_name = command_name(terminal_pid);
    let root_is_command = !windows
        && shell.is_some()
        && shell_name.is_some()
        && shell_name != shell.and_then(|value| normalize_child_command_name(value, windows))
        && !INTERACTIVE_SHELL_NAMES.contains(
            &shell_name
                .as_deref()
                .map(|name| name.strip_prefix('-').unwrap_or(name))
                .unwrap_or(""),
        );
    let empty: Vec<u64> = Vec::new();
    let children = table
        .children_by_parent
        .get(&terminal_pid)
        .unwrap_or(&empty);
    let child_pid = if root_is_command {
        Some(terminal_pid)
    } else {
        children.iter().copied().find(|pid| {
            shell_name.is_none()
                || command_name(*pid) != shell_name
                || table
                    .children_by_parent
                    .get(pid)
                    .is_some_and(|kids| !kids.is_empty())
                || matches!(foreground_process_group, Some(fg) if fg != Some(terminal_pid))
        })
    };
    let Some(child_pid) = child_pid else {
        return InspectResult {
            has_running_subprocess: false,
            child_command: None,
            process_ids: vec![],
        };
    };
    let mut process_ids = vec![terminal_pid];
    let mut seen: HashSet<u64> = HashSet::from([terminal_pid]);
    let mut pending = vec![terminal_pid];
    while let Some(parent_pid) = pending.pop() {
        if let Some(kids) = table.children_by_parent.get(&parent_pid) {
            for pid in kids {
                if seen.insert(*pid) {
                    process_ids.push(*pid);
                    pending.push(*pid);
                }
            }
        }
    }
    InspectResult {
        has_running_subprocess: true,
        child_command: command_name(child_pid).map(|name| truncate_terminal_wire_label(&name)),
        process_ids,
    }
}

/// `parseProcStatForegroundProcessGroup`.
pub fn parse_proc_stat_foreground_process_group(stat: &str) -> Option<i64> {
    let start = match stat.rfind(')') {
        Some(index) => index + 2,
        None => 1,
    };
    let rest = stat.get(start..)?;
    let field = rest.split(' ').nth(5)?;
    if field.is_empty() {
        return Some(0);
    }
    let digits = field.strip_prefix(['+', '-']).unwrap_or(field);
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    field.parse::<i64>().ok()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn pairs(entries: &[(&str, &str)]) -> Vec<(String, String)> {
        entries
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn poll_delay_backs_off_and_caps() {
        assert_eq!(poll_delay_ms(1000, 0, 10), 1000);
        assert_eq!(poll_delay_ms(1000, 3, 10), 8000);
        assert_eq!(poll_delay_ms(1000, 0, 900), 3600);
        assert_eq!(poll_delay_ms(1000, 10, 0), 60_000);
        assert_eq!(poll_delay_ms(1000, 0, 20_000), 60_000);
    }

    #[test]
    fn parses_the_posix_process_table() {
        let table = parse_posix_process_table(
            "  PID  PPID COMM\n  100     1 -zsh\n  200   100 vim\r\n  201   100 node\n  300   200 Google Chrome Helper\n bad line\n  400   999 \n",
        );
        assert_eq!(
            table.children_by_parent,
            HashMap::from([(1, vec![100]), (100, vec![200, 201]), (200, vec![300]),])
        );
        assert_eq!(
            table.command_by_id,
            HashMap::from([
                (100, "-zsh".to_string()),
                (200, "vim".to_string()),
                (201, "node".to_string()),
                (300, "Google Chrome Helper".to_string()),
            ])
        );
    }

    #[test]
    fn posix_lines_follow_the_regex_backtracking() {
        let table = parse_posix_process_table("1 0  \n2 0   \n3 0 a\rb\n4\t0\tx y \n5 0 -\n");
        assert_eq!(
            table.command_by_id,
            HashMap::from([
                (1, String::new()),
                (2, String::new()),
                (4, "x y".to_string()),
                (5, "-".to_string()),
            ])
        );
        assert_eq!(
            table.children_by_parent,
            HashMap::from([(0, vec![1, 2, 4, 5])])
        );
    }

    fn result(has: bool, command: Option<&str>, ids: &[u64]) -> InspectResult {
        InspectResult {
            has_running_subprocess: has,
            child_command: command.map(str::to_string),
            process_ids: ids.to_vec(),
        }
    }

    #[test]
    fn derives_the_running_subprocess() {
        let table = parse_posix_process_table(
            "  PID  PPID COMM\n  100     1 -zsh\n  200   100 vim\r\n  201   100 node\n  300   200 Google Chrome Helper\n bad line\n  400   999 \n",
        );
        assert_eq!(
            derive_subprocess_inspect_result(&table, 100, Some("/bin/zsh"), false, None),
            result(true, Some("vim"), &[100, 200, 201, 300])
        );
    }

    #[test]
    fn idle_shell_children_need_a_foreground_signal() {
        let idle = parse_posix_process_table("10 1 zsh\n11 10 zsh\n");
        assert_eq!(
            derive_subprocess_inspect_result(&idle, 10, Some("/bin/zsh"), false, None),
            result(false, None, &[])
        );
        assert_eq!(
            derive_subprocess_inspect_result(&idle, 10, Some("/bin/zsh"), false, Some(Some(11))),
            result(true, Some("zsh"), &[10, 11])
        );
        assert_eq!(
            derive_subprocess_inspect_result(&idle, 10, Some("/bin/zsh"), false, Some(Some(10))),
            result(false, None, &[])
        );
        assert_eq!(
            derive_subprocess_inspect_result(&idle, 10, Some("/bin/zsh"), false, Some(None)),
            result(true, Some("zsh"), &[10, 11])
        );
    }

    #[test]
    fn an_execed_root_is_the_command_itself() {
        let exec = parse_posix_process_table("10 1 htop\n");
        assert_eq!(
            derive_subprocess_inspect_result(&exec, 10, Some("/bin/zsh"), false, None),
            result(true, Some("htop"), &[10])
        );
        assert_eq!(
            derive_subprocess_inspect_result(&exec, 10, Some("/bin/zsh"), true, None),
            result(false, None, &[])
        );
        let bash = parse_posix_process_table("10 1 bash\n");
        assert_eq!(
            derive_subprocess_inspect_result(&bash, 10, Some("/bin/zsh"), false, None),
            result(false, None, &[])
        );
        assert_eq!(
            derive_subprocess_inspect_result(&exec, 10, None, false, None),
            result(false, None, &[])
        );
    }

    #[test]
    fn windows_tables_normalize_exe_names() {
        let processes = [
            (5, 4, " pwsh.exe ".to_string()),
            (6, 5, "node.exe".to_string()),
            (7, 6, "esbuild.exe".to_string()),
        ];
        let table = process_table_from_processes(&processes);
        assert_eq!(
            derive_subprocess_inspect_result(
                &table,
                5,
                Some("C:\\Windows\\System32\\pwsh.exe"),
                true,
                None,
            ),
            result(true, Some("node"), &[5, 6, 7])
        );
    }

    #[test]
    fn a_windows_name_may_end_in_wide_characters() {
        for name in ["é日", "日本", "日本.exe"] {
            assert_eq!(
                normalize_child_command_name(name, true).as_deref(),
                Some(name.trim_end_matches(".exe"))
            );
        }
    }

    #[test]
    fn proc_stat_foreground_group_comes_after_the_last_paren() {
        assert_eq!(
            parse_proc_stat_foreground_process_group(
                "1234 (my (odd) proc) S 1 1234 1234 34816 5678 4194304 0"
            ),
            Some(5678)
        );
        assert_eq!(
            parse_proc_stat_foreground_process_group("12 (x) S 1 2 3 4"),
            None
        );
        assert_eq!(parse_proc_stat_foreground_process_group("garbage"), None);
    }

    #[test]
    fn env_keys_are_excluded_like_node() {
        for key in [
            "ORTRES_X",
            "ortres_y",
            "VITE_PORT",
            "Port",
            "TMUX",
            "ELECTRON_RUN_AS_NODE",
        ] {
            assert!(should_exclude_env_key(key), "{key}");
        }
        assert!(!should_exclude_env_key("PATH"));
    }

    #[test]
    fn spawn_env_drops_only_the_launchers_npm_prefix() {
        let nvm = "/home/user/.nvm/versions/node/v22/bin/node";
        let nvm_prefix = "/home/user/.nvm/versions/node/v22";
        let base = pairs(&[
            ("npm_node_execpath", nvm),
            ("npm_config_prefix", nvm_prefix),
            ("npm_config_registry", "https://registry.npmjs.org/"),
        ]);
        let env = spawn_env(&base, None, false, "/home/user", "th-1", "1.1.0");
        assert!(!env.iter().any(|(key, _)| key == "npm_config_prefix"));
        assert_eq!(
            env.iter()
                .find(|(key, _)| key == "npm_config_registry")
                .map(|(_, value)| value.as_str()),
            Some("https://registry.npmjs.org/")
        );

        let brew = "/opt/homebrew/Cellar/node/26.15.1_2/bin/node";
        let base = pairs(&[
            ("npm_node_execpath", brew),
            ("npm_config_prefix", "/opt/homebrew"),
        ]);
        let env = spawn_env(&base, None, false, "/Users/u", "th-2", "1.1.0");
        assert!(!env.iter().any(|(key, _)| key == "npm_config_prefix"));

        let custom = "/home/user/custom-prefix";
        let base = pairs(&[("npm_node_execpath", nvm), ("npm_config_prefix", custom)]);
        let env = spawn_env(&base, None, false, "/home/user", "th-3", "1.1.0");
        assert_eq!(
            env.iter()
                .find(|(key, _)| key == "npm_config_prefix")
                .map(|(_, value)| value.as_str()),
            Some(custom)
        );
    }

    #[test]
    fn spawn_env_matches_node() {
        assert_eq!(
            spawn_env(
                &pairs(&[
                    ("PATH", "/usr/bin"),
                    ("ORTRES_SECRET", "s"),
                    ("TERM_PROGRAM", "Apple_Terminal"),
                    ("TERM_PROGRAM_VERSION", "455"),
                    ("Home", "/h"),
                ]),
                None,
                false,
                "/home/u",
                "th-1",
                "1.1.0",
            ),
            pairs(&[
                ("PATH", "/usr/bin"),
                ("TERM_PROGRAM", "t3code"),
                ("TERM_PROGRAM_VERSION", "1.1.0"),
                ("Home", "/h"),
                ("ORTRES_THREAD_ID", "th-1"),
                ("COLORTERM", "truecolor"),
                ("fish_features", "no-query-term"),
            ])
        );
        assert_eq!(
            spawn_env(
                &pairs(&[
                    ("Path", "C:\\bin"),
                    ("TERM_PROGRAM", "vscode"),
                    ("fish_features", "qmark-noglob"),
                ]),
                Some(&pairs(&[
                    ("PATH", "C:\\x"),
                    ("CODEX_HOME", "~"),
                    ("COLORTERM", "24bit"),
                ])),
                true,
                "C:\\Users\\u",
                "th-2",
                "1.1.0",
            ),
            pairs(&[
                ("Path", "C:\\x"),
                ("fish_features", "qmark-noglob,no-query-term"),
                ("TERM_PROGRAM", "t3code"),
                ("TERM_PROGRAM_VERSION", "1.1.0"),
                ("CODEX_HOME", "C:\\Users\\u"),
                ("COLORTERM", "24bit"),
                ("ORTRES_THREAD_ID", "th-2"),
            ])
        );
        assert_eq!(
            spawn_env(
                &pairs(&[("COLORTERM", "256"), ("fish_features", "query-term")]),
                Some(&pairs(&[("CLAUDE_CONFIG_DIR", "~/cfg"), ("FOO", "~/x")])),
                false,
                "/home/u",
                "th-3",
                "1.1.0",
            ),
            pairs(&[
                ("COLORTERM", "256"),
                ("fish_features", "query-term"),
                ("TERM_PROGRAM", "t3code"),
                ("TERM_PROGRAM_VERSION", "1.1.0"),
                ("CLAUDE_CONFIG_DIR", "/home/u/cfg"),
                ("FOO", "~/x"),
                ("ORTRES_THREAD_ID", "th-3"),
            ])
        );
        assert_eq!(
            spawn_env(
                &pairs(&[
                    ("APPDIR", "/tmp/.mount_x/"),
                    ("APPIMAGE", "/a.AppImage"),
                    ("PATH", "/tmp/.mount_x/usr/bin:/usr/bin"),
                    ("LD_LIBRARY_PATH", "/tmp/.mount_x/lib;/tmp/.mount_x"),
                    ("XDG_DATA_DIRS", "/tmp/.mount_x/share:"),
                    ("OWD", "/w"),
                ]),
                None,
                false,
                "/home/u",
                "th-4",
                "1.1.0",
            ),
            pairs(&[
                ("PATH", "/usr/bin"),
                ("XDG_DATA_DIRS", ":"),
                ("TERM_PROGRAM", "t3code"),
                ("TERM_PROGRAM_VERSION", "1.1.0"),
                ("ORTRES_THREAD_ID", "th-4"),
                ("COLORTERM", "truecolor"),
                ("fish_features", "no-query-term"),
            ])
        );
    }

    #[test]
    fn home_expansion_matches_path_join() {
        assert_eq!(
            expand_home_variable("CLAUDE_CONFIG_DIR", "~/cfg", "/home/u", true),
            "\\home\\u\\cfg"
        );
        assert_eq!(
            expand_home_variable("CODEX_HOME", "~/a/b", "C:\\Users\\u", true),
            "C:\\Users\\u\\a\\b"
        );
        assert_eq!(
            expand_home_variable("CODEX_HOME", "~/x/y", "/home/u/", false),
            "/home/u/x/y"
        );
        assert_eq!(expand_home_variable("GROK_HOME", "~", "/h", false), "/h");
        assert_eq!(expand_home_variable("OTHER", "~/x", "/h", false), "~/x");
    }
}
