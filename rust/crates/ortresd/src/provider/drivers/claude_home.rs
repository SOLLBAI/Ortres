#![allow(dead_code)]

//! Port of `apps/server/src/provider/Drivers/ClaudeHome.ts` and the settings
//! environment subset of `apps/server/src/provider/Drivers/ClaudeSkills.ts`.

use serde_json::Value;

use crate::lenient_json::parse_lenient_json;
use crate::terminal_process::{expand_home_variable, strip_app_image_runtime_env};
use ortres_paths::{expand_home_path, normalize_posix_path, normalize_win32_path};
use ortres_shared::host_process::{home_directory, platform as host_platform};
use ortres_shared::js_text::js_trim;

pub type HostEnvironment = Vec<(String, String)>;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeSettings {
    pub binary_path: String,
    pub home_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderInstanceEnvironmentVariable {
    pub name: String,
    pub value: Option<String>,
    pub sensitive: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClaudeSettingsEnv {
    pub anthropic_base_url: Option<String>,
    pub claude_code_entrypoint: Option<String>,
    pub claude_code_plugin_dirs: Option<String>,
    pub claude_code_enable_gateway_model_discovery: Option<Value>,
    pub claude_code_gateway_model_discovery_timeout_ms: Option<Value>,
}

const CLAUDE_HOST_SESSION_VARIABLES: [&str; 12] = [
    "CLAUDECODE",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_HOST_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_DESKTOP_APP_VERSION",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
    "CLAUDE_AGENT_SDK_VERSION",
];

fn is_win_sep(ch: char) -> bool {
    ch == '\\' || ch == '/'
}

fn strip_verbatim_path(path: &str) -> String {
    if !cfg!(windows) {
        return path.to_string();
    }
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        return rest.to_string();
    }
    path.to_string()
}

fn current_dir_string() -> String {
    std::env::current_dir()
        .map(|path| strip_verbatim_path(&path.to_string_lossy()))
        .unwrap_or_else(|_| {
            if cfg!(windows) {
                r"C:\".to_string()
            } else {
                "/".to_string()
            }
        })
}

fn join_paths(parts: &[&str]) -> String {
    let windows = cfg!(windows);
    let separator = if windows { '\\' } else { '/' };
    let mut joined = String::new();
    for part in parts {
        if part.is_empty() {
            continue;
        }
        if !joined.is_empty() {
            joined.push(separator);
        }
        joined.push_str(part);
    }
    if joined.is_empty() {
        return ".".to_string();
    }
    if windows {
        normalize_win32_path(&joined)
    } else {
        normalize_posix_path(&joined)
    }
}

fn windows_root_len(path: &str) -> usize {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && is_win_sep(bytes[0] as char) && is_win_sep(bytes[1] as char) {
        let rest = &path[2..];
        let Some(server_end) = rest.find(['\\', '/']) else {
            return path.len();
        };
        let after_server = 2 + server_end + 1;
        return match path[after_server..].find(['\\', '/']) {
            Some(share_end) => after_server + share_end + 1,
            None => path.len(),
        };
    }
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && is_win_sep(bytes[2] as char)
    {
        return 3;
    }
    if bytes.first().is_some_and(|byte| is_win_sep(*byte as char)) {
        return 1;
    }
    0
}

fn windows_device_root(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return format!("{}\\", &path[..2]);
    }
    let root_len = windows_root_len(path);
    if root_len > 0 {
        return path[..root_len].to_string();
    }
    "\\".to_string()
}

fn normalize_resolved_absolute(value: &str) -> String {
    if cfg!(windows) {
        let mut resolved = normalize_win32_path(value);
        let root_len = windows_root_len(&resolved);
        while resolved.len() > root_len
            && resolved
                .as_bytes()
                .last()
                .is_some_and(|byte| is_win_sep(*byte as char))
        {
            resolved.pop();
        }
        resolved
    } else {
        let mut resolved = normalize_posix_path(value);
        while resolved.len() > 1 && resolved.ends_with('/') {
            resolved.pop();
        }
        resolved
    }
}

fn is_windows_rooted_absolute(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() >= 2 && is_win_sep(bytes[0] as char) && is_win_sep(bytes[1] as char) {
        return true;
    }
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && is_win_sep(bytes[2] as char)
}

/// Node's `path.resolve(value)` for one argument.
pub(crate) fn resolve_path(value: &str) -> String {
    let cwd = current_dir_string();
    if !cfg!(windows) {
        if value.starts_with('/') {
            return normalize_resolved_absolute(value);
        }
        let separator = if cwd.ends_with('/') { "" } else { "/" };
        return normalize_resolved_absolute(&format!("{cwd}{separator}{value}"));
    }
    if is_windows_rooted_absolute(value) {
        return normalize_resolved_absolute(value);
    }
    let bytes = value.as_bytes();
    if bytes.first().is_some_and(|byte| is_win_sep(*byte as char)) {
        let root = windows_device_root(&cwd);
        return normalize_resolved_absolute(&format!("{root}{value}"));
    }
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = &value[..2];
        let cwd_bytes = cwd.as_bytes();
        let same_drive =
            cwd_bytes.len() >= 2 && cwd_bytes[1] == b':' && cwd[..2].eq_ignore_ascii_case(drive);
        if same_drive {
            return normalize_resolved_absolute(&format!("{cwd}\\{}", &value[2..]));
        }
        return normalize_resolved_absolute(&format!("{drive}\\{}", &value[2..]));
    }
    let separator = if cwd.ends_with('\\') || cwd.ends_with('/') {
        ""
    } else {
        "\\"
    };
    normalize_resolved_absolute(&format!("{cwd}{separator}{value}"))
}

/// Node's `path.resolve(base, value)` for two arguments.
fn resolve_from(base: &str, value: &str) -> String {
    if cfg!(windows) {
        if is_windows_rooted_absolute(value) {
            return resolve_path(value);
        }
        let bytes = value.as_bytes();
        if bytes.first().is_some_and(|byte| is_win_sep(*byte as char)) {
            let root = windows_device_root(base);
            return normalize_resolved_absolute(&format!("{root}{value}"));
        }
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let drive = &value[..2];
            let base_bytes = base.as_bytes();
            let same_drive = base_bytes.len() >= 2
                && base_bytes[1] == b':'
                && base[..2].eq_ignore_ascii_case(drive);
            if same_drive {
                return normalize_resolved_absolute(&format!("{base}\\{}", &value[2..]));
            }
            return normalize_resolved_absolute(&format!("{drive}\\{}", &value[2..]));
        }
    } else if value.starts_with('/') {
        return normalize_resolved_absolute(value);
    }
    let joined = join_paths(&[base, value]);
    resolve_path(&joined)
}

/// Node's `path.dirname`.
fn dirname_path(value: &str) -> String {
    if !cfg!(windows) {
        let trimmed = value.trim_end_matches('/');
        if trimmed.is_empty() {
            return if value.starts_with('/') {
                "/".to_string()
            } else {
                ".".to_string()
            };
        }
        return match trimmed.rfind('/') {
            None => ".".to_string(),
            Some(0) => "/".to_string(),
            Some(index) => {
                let parent = trimmed[..index].trim_end_matches('/');
                if parent.is_empty() {
                    "/".to_string()
                } else {
                    parent.to_string()
                }
            }
        };
    }
    if value.is_empty() {
        return ".".to_string();
    }
    let root_len = windows_root_len(value);
    if root_len > 0 && value.len() <= root_len {
        return value.to_string();
    }
    let trimmed_end = value.trim_end_matches(['/', '\\']).len();
    let slice = &value[..trimmed_end];
    let Some(last_sep) = slice.rfind(['/', '\\']) else {
        if slice.len() >= 2
            && slice.as_bytes()[0].is_ascii_alphabetic()
            && slice.as_bytes()[1] == b':'
        {
            return slice[..2].to_string();
        }
        return ".".to_string();
    };
    if last_sep < root_len {
        return value[..root_len].to_string();
    }
    if last_sep == 0 {
        return value[..1].to_string();
    }
    let parent = slice[..last_sep].trim_end_matches(['/', '\\']);
    if parent.is_empty() {
        value[..1].to_string()
    } else {
        parent.to_string()
    }
}

fn basename_path(value: &str) -> &str {
    let trimmed = if cfg!(windows) {
        value.trim_end_matches(['/', '\\'])
    } else {
        value.trim_end_matches('/')
    };
    if trimmed.is_empty() {
        return "";
    }
    let last_sep = if cfg!(windows) {
        trimmed.rfind(['/', '\\'])
    } else {
        trimmed.rfind('/')
    };
    match last_sep {
        Some(index) => &trimmed[index + 1..],
        None => trimmed,
    }
}

fn find_env_exact<'a>(environment: &'a [(String, String)], name: &str) -> Option<&'a str> {
    environment
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn set_env_value(environment: &mut HostEnvironment, key: &str, value: String) {
    if let Some(entry) = environment.iter_mut().find(|(name, _)| name == key) {
        entry.1 = value;
    } else {
        environment.push((key.to_string(), value));
    }
}

fn expand_home_for_host(value: &str) -> String {
    let home = home_directory();
    expand_home_path(value, &home)
}

pub fn resolve_claude_home_path(
    config: &ClaudeSettings,
    environment: Option<&[(String, String)]>,
) -> String {
    let home_path = js_trim(&config.home_path);
    if !home_path.is_empty() {
        return resolve_path(&expand_home_for_host(home_path));
    }
    let inherited = environment
        .and_then(|environment| find_env_exact(environment, "CLAUDE_CONFIG_DIR"))
        .map(js_trim)
        .unwrap_or("");
    if !inherited.is_empty() {
        return resolve_path(inherited);
    }
    let home = home_directory();
    resolve_path(&join_paths(&[&home, ".claude"]))
}

pub fn make_claude_environment(
    config: &ClaudeSettings,
    base_env: &[(String, String)],
) -> HostEnvironment {
    if js_trim(&config.home_path).is_empty() {
        return base_env.to_vec();
    }
    let resolved_home_path = resolve_claude_home_path(config, None);
    let mut environment = base_env.to_vec();
    set_env_value(&mut environment, "CLAUDE_CONFIG_DIR", resolved_home_path);
    environment
}

pub(crate) fn merge_provider_instance_environment(
    environment: Option<&[ProviderInstanceEnvironmentVariable]>,
    base_env: &[(String, String)],
) -> HostEnvironment {
    let mut host_env = strip_app_image_runtime_env(base_env.to_vec());
    let Some(environment) = environment else {
        return host_env;
    };
    if environment.is_empty() {
        return host_env;
    }
    let home = home_directory();
    let windows = host_platform() == "win32";
    for variable in environment {
        let Some(value) = variable.value.as_deref() else {
            continue;
        };
        let name = if windows {
            variable.name.to_uppercase()
        } else {
            variable.name.clone()
        };
        if windows {
            host_env.retain(|(key, _)| key.to_uppercase() != name);
        }
        let expanded = expand_home_variable(&name, value, &home, windows);
        set_env_value(&mut host_env, &name, expanded);
    }
    host_env
}

fn windows_environment_value(environment: &[(String, String)], name: &str) -> Option<String> {
    let key = name.to_lowercase();
    environment
        .iter()
        .find(|(candidate, _)| candidate.to_lowercase() == key)
        .map(|(_, value)| js_trim(value).to_string())
}

fn claude_managed_directory(platform: &str, environment: &[(String, String)]) -> Option<String> {
    if platform == "darwin" {
        return Some("/Library/Application Support/ClaudeCode".to_string());
    }
    if platform == "win32" {
        let program_files = windows_environment_value(environment, "ProgramFiles")?;
        if program_files.is_empty() {
            return None;
        }
        return Some(join_paths(&[&program_files, "ClaudeCode"]));
    }
    Some("/etc/claude-code".to_string())
}

fn claude_managed_settings_paths(platform: &str, environment: &[(String, String)]) -> Vec<String> {
    let mut paths = Vec::new();
    if platform == "win32"
        && let Some(program_data) = windows_environment_value(environment, "ProgramData")
        && !program_data.is_empty()
    {
        paths.push(join_paths(&[
            &program_data,
            "ClaudeCode",
            "managed-settings.json",
        ]));
    }
    if let Some(managed_directory) = claude_managed_directory(platform, environment) {
        paths.push(join_paths(&[&managed_directory, "managed-settings.json"]));
    }
    paths
}

fn resolve_claude_config_dir_path(
    config: &ClaudeSettings,
    environment: &[(String, String)],
    cwd: Option<&str>,
) -> String {
    let home_path = js_trim(&config.home_path);
    if !home_path.is_empty() {
        return resolve_path(&expand_home_for_host(home_path));
    }
    let environment_config_dir = find_env_exact(environment, "CLAUDE_CONFIG_DIR")
        .map(js_trim)
        .unwrap_or("");
    if !environment_config_dir.is_empty() {
        return match cwd.filter(|value| !value.is_empty()) {
            Some(cwd) => resolve_from(cwd, environment_config_dir),
            None => resolve_path(environment_config_dir),
        };
    }
    let home = home_directory();
    join_paths(&[&home, ".claude"])
}

fn string_field(
    environment: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<String>, ()> {
    match environment.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(()),
    }
}

fn decode_claude_settings_env(contents: &str) -> Option<ClaudeSettingsEnv> {
    let parsed = parse_lenient_json(contents)?;
    let Value::Object(root) = parsed else {
        return None;
    };
    let environment = match root.get("env") {
        None => return Some(ClaudeSettingsEnv::default()),
        Some(Value::Object(environment)) => environment,
        Some(_) => return None,
    };
    Some(ClaudeSettingsEnv {
        anthropic_base_url: string_field(environment, "ANTHROPIC_BASE_URL").ok()?,
        claude_code_entrypoint: string_field(environment, "CLAUDE_CODE_ENTRYPOINT").ok()?,
        claude_code_plugin_dirs: string_field(environment, "CLAUDE_CODE_PLUGIN_DIRS").ok()?,
        claude_code_enable_gateway_model_discovery: environment
            .get("CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY")
            .cloned(),
        claude_code_gateway_model_discovery_timeout_ms: environment
            .get("CLAUDE_CODE_GATEWAY_MODEL_DISCOVERY_TIMEOUT_MS")
            .cloned(),
    })
}

fn merge_settings_env(target: &mut ClaudeSettingsEnv, source: ClaudeSettingsEnv) {
    if source.anthropic_base_url.is_some() {
        target.anthropic_base_url = source.anthropic_base_url;
    }
    if source.claude_code_entrypoint.is_some() {
        target.claude_code_entrypoint = source.claude_code_entrypoint;
    }
    if source.claude_code_plugin_dirs.is_some() {
        target.claude_code_plugin_dirs = source.claude_code_plugin_dirs;
    }
    if source.claude_code_enable_gateway_model_discovery.is_some() {
        target.claude_code_enable_gateway_model_discovery =
            source.claude_code_enable_gateway_model_discovery;
    }
    if source
        .claude_code_gateway_model_discovery_timeout_ms
        .is_some()
    {
        target.claude_code_gateway_model_discovery_timeout_ms =
            source.claude_code_gateway_model_discovery_timeout_ms;
    }
}

pub fn read_claude_settings_env(
    config: &ClaudeSettings,
    cwd: Option<&str>,
    environment: &[(String, String)],
) -> ClaudeSettingsEnv {
    let platform = host_platform();
    let config_dir_path = resolve_claude_config_dir_path(config, environment, cwd);
    let mut settings_paths = vec![join_paths(&[&config_dir_path, "settings.json"])];
    settings_paths.extend(claude_managed_settings_paths(platform, environment));
    let mut settings_env = ClaudeSettingsEnv::default();
    for settings_path in settings_paths {
        let Ok(contents) = std::fs::read_to_string(&settings_path) else {
            continue;
        };
        let Some(parsed) = decode_claude_settings_env(&contents) else {
            continue;
        };
        merge_settings_env(&mut settings_env, parsed);
    }
    settings_env
}

pub fn merge_claude_process_environment(
    config: &ClaudeSettings,
    instance_environment: Option<&[ProviderInstanceEnvironmentVariable]>,
    host_environment: &[(String, String)],
) -> HostEnvironment {
    let mut base_environment = host_environment.to_vec();
    set_env_value(
        &mut base_environment,
        "CLAUDE_CODE_ENTRYPOINT",
        "t3-code".to_string(),
    );
    base_environment.retain(|(name, _)| {
        !CLAUDE_HOST_SESSION_VARIABLES.contains(&name.as_str()) && name != "ELECTRON_RUN_AS_NODE"
    });
    let mut environment =
        merge_provider_instance_environment(instance_environment, &base_environment);
    let settings_entrypoint = read_claude_settings_env(config, None, &environment)
        .claude_code_entrypoint
        .filter(|entrypoint| !entrypoint.is_empty());
    if let Some(entrypoint) = settings_entrypoint {
        set_env_value(&mut environment, "CLAUDE_CODE_ENTRYPOINT", entrypoint);
    }
    environment
}

pub fn has_claude_managed_mcp_config() -> bool {
    let platform = host_platform();
    let managed_mcp_config_path = if platform == "darwin" {
        "/Library/Application Support/ClaudeCode/managed-mcp.json"
    } else if platform == "win32" {
        r"C:\Program Files\ClaudeCode\managed-mcp.json"
    } else {
        "/etc/claude-code/managed-mcp.json"
    };
    std::path::Path::new(managed_mcp_config_path)
        .try_exists()
        .unwrap_or(false)
}

fn git_pointer_git_dir(pointer: &str) -> Option<String> {
    pointer.lines().find_map(|line| {
        let rest = line.strip_prefix("gitdir:")?;
        let git_dir = js_trim(rest);
        if git_dir.is_empty() {
            None
        } else {
            Some(git_dir.to_string())
        }
    })
}

fn main_checkout_root(checkout: &str) -> String {
    let pointer_path = join_paths(&[checkout, ".git"]);
    let Ok(pointer) = std::fs::read_to_string(&pointer_path) else {
        return checkout.to_string();
    };
    let Some(git_dir) = git_pointer_git_dir(&pointer) else {
        return checkout.to_string();
    };
    let worktree_git_dir = resolve_from(checkout, &git_dir);
    let common_dir_path = join_paths(&[&worktree_git_dir, "commondir"]);
    let Ok(common_dir) = std::fs::read_to_string(&common_dir_path) else {
        return checkout.to_string();
    };
    let common = resolve_from(&worktree_git_dir, js_trim(&common_dir));
    if basename_path(&common) == ".git" {
        dirname_path(&common)
    } else {
        checkout.to_string()
    }
}

pub fn claude_local_settings_directory(cwd: &str) -> String {
    if host_platform() == "win32" {
        return cwd.to_string();
    }
    let home = home_directory();
    let mut directory = cwd.to_string();
    loop {
        let git_path = join_paths(&[&directory, ".git"]);
        let is_checkout = std::path::Path::new(&git_path)
            .try_exists()
            .unwrap_or(false);
        if is_checkout {
            let root = main_checkout_root(&directory);
            return if root == home { cwd.to_string() } else { root };
        }
        let parent = dirname_path(&directory);
        if parent == directory {
            return cwd.to_string();
        }
        directory = parent;
    }
}

pub fn make_claude_continuation_group_key(
    config: &ClaudeSettings,
    environment: Option<&[(String, String)]>,
) -> String {
    let resolved_home_path = resolve_claude_home_path(config, environment);
    format!("claude:home:{resolved_home_path}")
}

pub fn make_claude_capabilities_cache_key(
    config: &ClaudeSettings,
    cwd: Option<&str>,
    environment: Option<&[(String, String)]>,
) -> String {
    let resolved_home_path = resolve_claude_home_path(config, environment);
    format!(
        "{}\0{resolved_home_path}\0{}",
        config.binary_path,
        cwd.unwrap_or("")
    )
}

fn quote_path(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

pub fn claude_signed_out_message(config_dir: Option<&str>, cwd: &str) -> String {
    let configuration = match config_dir {
        Some(config_dir) => format!(
            " from {}, with CLAUDE_CONFIG_DIR set to {}",
            quote_path(cwd),
            quote_path(config_dir)
        ),
        None => String::new(),
    };
    format!(
        "Claude could not authenticate. For subscription login, run `claude auth login` on this environment's machine{configuration}, then start a new thread. For API-key authentication, check this instance's configured credentials."
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;

    use pretty_assertions::assert_eq;

    use super::*;

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir()
                .join(format!("{prefix}{}-{stamp}-{unique}", std::process::id()));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn environment_map(environment: &[(String, String)]) -> HashMap<String, String> {
        environment.iter().cloned().collect()
    }

    fn env_value<'a>(environment: &'a [(String, String)], name: &str) -> Option<&'a str> {
        environment
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn resolves_configured_claude_home_and_stamps_keys() {
        let home_path = "~/.claude-work";
        let resolved = resolve_path(&join_paths(&[&home_directory(), ".claude-work"]));
        let config = ClaudeSettings {
            binary_path: "claude".to_string(),
            home_path: home_path.to_string(),
        };
        assert_eq!(resolve_claude_home_path(&config, None), resolved);
        let environment = make_claude_environment(&config, &[]);
        assert_eq!(
            env_value(&environment, "CLAUDE_CONFIG_DIR"),
            Some(resolved.as_str())
        );
        assert_eq!(
            make_claude_continuation_group_key(&config, None),
            format!("claude:home:{resolved}")
        );
        assert_eq!(
            make_claude_capabilities_cache_key(&config, None, None),
            format!("claude\0{resolved}\0")
        );
    }

    #[test]
    fn uses_inherited_config_dir_when_home_path_is_empty() {
        let inherited = resolve_path("/tmp/claude-inherited");
        let environment = vec![("CLAUDE_CONFIG_DIR".to_string(), inherited.clone())];
        let empty = ClaudeSettings {
            binary_path: String::new(),
            home_path: String::new(),
        };
        assert_eq!(
            resolve_claude_home_path(&empty, Some(&environment)),
            inherited
        );
        assert_eq!(
            make_claude_continuation_group_key(&empty, Some(&environment)),
            format!("claude:home:{inherited}")
        );
        let explicit = ClaudeSettings {
            binary_path: String::new(),
            home_path: "~/.claude-work".to_string(),
        };
        let expected = resolve_path(&join_paths(&[&home_directory(), ".claude-work"]));
        assert_eq!(
            resolve_claude_home_path(&explicit, Some(&environment)),
            expected
        );
    }

    #[test]
    fn separates_capability_probes_by_cwd() {
        let config = ClaudeSettings {
            binary_path: "claude".to_string(),
            home_path: String::new(),
        };
        let first = make_claude_capabilities_cache_key(&config, Some("/repo-a"), None);
        let second = make_claude_capabilities_cache_key(&config, Some("/repo-b"), None);
        assert_ne!(first, second);
    }

    #[test]
    fn drops_launching_session_and_electron_flag_and_labels_entrypoint() {
        let temp = TempDir::new("t3-claude-home-");
        let home_path = temp.path().to_string_lossy().into_owned();
        let config = ClaudeSettings {
            binary_path: "claude".to_string(),
            home_path: home_path.clone(),
        };
        let host = vec![
            ("CLAUDE_CODE_ENTRYPOINT", "claude-desktop"),
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_SESSION_ID", "host-session"),
            ("CLAUDE_CODE_MESSAGING_SOCKET", "/tmp/host-claude.sock"),
            ("CLAUDE_EFFORT", "high"),
            ("ELECTRON_RUN_AS_NODE", "1"),
            ("KEEP", "1"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect::<Vec<_>>();
        let instance = vec![
            ProviderInstanceEnvironmentVariable {
                name: "CLAUDE_CODE_ENTRYPOINT".to_string(),
                value: Some("instance".to_string()),
                sensitive: false,
            },
            ProviderInstanceEnvironmentVariable {
                name: "CLAUDE_EFFORT".to_string(),
                value: Some("low".to_string()),
                sensitive: false,
            },
        ];

        assert_eq!(
            environment_map(&merge_claude_process_environment(&config, None, &host)),
            HashMap::from([
                ("CLAUDE_CODE_ENTRYPOINT".to_string(), "t3-code".to_string()),
                ("KEEP".to_string(), "1".to_string()),
            ])
        );
        assert_eq!(
            environment_map(&merge_claude_process_environment(
                &config,
                Some(&instance),
                &host
            )),
            HashMap::from([
                ("CLAUDE_CODE_ENTRYPOINT".to_string(), "instance".to_string()),
                ("CLAUDE_EFFORT".to_string(), "low".to_string()),
                ("KEEP".to_string(), "1".to_string()),
            ])
        );

        std::fs::write(
            temp.path().join("settings.json"),
            r#"{"env":{"CLAUDE_CODE_ENTRYPOINT":"custom"}}"#,
        )
        .expect("write settings");
        let merged = environment_map(&merge_claude_process_environment(
            &config,
            Some(&instance),
            &host,
        ));
        assert_eq!(
            merged.get("CLAUDE_CODE_ENTRYPOINT").map(String::as_str),
            Some("custom")
        );
    }

    #[test]
    fn resolves_worktree_local_settings_from_common_git_dir() {
        let temp = TempDir::new("t3-claude-worktree-");
        let main_checkout = temp.path().join("main");
        let worktree = temp.path().join("worktree");
        let worktree_git_dir = main_checkout.join(".git").join("worktrees").join("feature");
        std::fs::create_dir_all(&worktree_git_dir).expect("create worktree git dir");
        std::fs::create_dir_all(worktree.join("nested")).expect("create nested worktree dir");
        std::fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", worktree_git_dir.to_string_lossy()),
        )
        .expect("write git pointer");
        std::fs::write(worktree_git_dir.join("commondir"), "../..\n").expect("write commondir");

        let main_checkout_string = main_checkout.to_string_lossy().into_owned();
        let nested = worktree.join("nested").to_string_lossy().into_owned();
        let expected = if cfg!(windows) {
            nested.clone()
        } else {
            main_checkout_string
        };
        assert_eq!(claude_local_settings_directory(&nested), expected);
    }

    #[test]
    fn reads_settings_env_leniently_with_later_files_winning() {
        let temp = TempDir::new("t3-claude-settings-");
        let home_path = temp.path().to_string_lossy().into_owned();
        std::fs::write(
            temp.path().join("settings.json"),
            "{\n  // comment\n  \"env\": {\n    \"ANTHROPIC_BASE_URL\": \"https://example.test\",\n    \"CLAUDE_CODE_ENTRYPOINT\": \"custom\",\n    \"CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY\": false,\n  },\n}",
        )
        .expect("write settings");
        let config = ClaudeSettings {
            binary_path: String::new(),
            home_path,
        };
        let environment = read_claude_settings_env(&config, None, &[]);
        assert_eq!(
            environment.anthropic_base_url.as_deref(),
            Some("https://example.test")
        );
        assert_eq!(
            environment.claude_code_entrypoint.as_deref(),
            Some("custom")
        );
        assert_eq!(
            environment.claude_code_enable_gateway_model_discovery,
            Some(serde_json::Value::Bool(false))
        );
    }

    #[test]
    fn formats_signed_out_message_with_configuration() {
        assert_eq!(
            claude_signed_out_message(None, "/repo"),
            "Claude could not authenticate. For subscription login, run `claude auth login` on this environment's machine, then start a new thread. For API-key authentication, check this instance's configured credentials."
        );
        assert_eq!(
            claude_signed_out_message(Some("/tmp/claude \"dir\""), "/repo"),
            "Claude could not authenticate. For subscription login, run `claude auth login` on this environment's machine from \"/repo\", with CLAUDE_CONFIG_DIR set to \"/tmp/claude \\\"dir\\\"\", then start a new thread. For API-key authentication, check this instance's configured credentials."
        );
    }
}
