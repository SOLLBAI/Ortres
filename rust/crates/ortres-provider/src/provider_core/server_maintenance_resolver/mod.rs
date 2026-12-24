#![allow(dead_code)]

//! Port of `packages/provider-core/src/server/maintenanceResolver.ts` lines 1–301 (part 1 of 6).
//!
//! Shared constants, env compaction, shell quoting, and capability builders:
//! `LATEST_VERSION_TIMEOUT_MS`, `PROBE_TIMEOUT_MS`, `PROBE_MAX_BYTES`,
//! `WRAPPER_SCRIPT_MAX_BYTES`, `PROVIDER_UPDATE_ACTION_TOAST_MESSAGE`,
//! `MAINTENANCE_CAPABILITIES_CACHE_TTL`, `compactEnv`,
//! `CommandLookupEnvConfig`, `readCommandLookupEnv`,
//! `ProviderMaintenanceResolutionContext`, `ProviderMaintenanceResolverServices`,
//! `ProviderMaintenanceCapabilitiesResolver`,
//! `PackageManagedProviderMaintenanceDefinition`, `MiseProviderTool`,
//! `NpmLatestVersionResponse`, `nonEmptyString`, `quoteShellWord`, `safeWord`,
//! `quoteUpdateExecutable`, `quoted`, `makeProviderMaintenanceCapabilities`,
//! `platform`, `update`, `makeTargetedProviderUpdateAction`, `packageName`,
//! `packageIndex`, `args`, `previous`, `commandIndex`, plus
//! `resolveLatestProviderUpdateAction`, `makeManualOnlyProviderMaintenanceCapabilities`,
//! `normalizeCommandPath`, and the global-command-path predicates. Depends on the
//! `collectStreamText` (#1906), `ProviderLatestVersions` (#1904), `HostProcess`
//! (#1944), `shell` (#2120–#2191), `envTrampoline` (#2113), and maintenance
//! contracts ports; the remaining declarations (lines 302–1578) belong to parts 2–6.
//!
//! The `@ortres/contracts` maintenance types are not generated into
//! `ortres-types` yet, so the fields this part returns are modelled locally.

pub mod claude_maintenance;
pub mod is_win_get_claude_command_path;
pub mod make_cached_provider_maintenance_resolution;
pub mod npm_prefix;
pub mod parse_npm_pack_version;

#[cfg(test)]
mod maintenance_resolver_tests;

use std::collections::HashMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const LATEST_VERSION_TIMEOUT_MS: u64 = 4_000;
pub const PROBE_TIMEOUT_MS: u64 = 10_000;
pub const PROBE_MAX_BYTES: usize = 256 * 1_024;
pub const WRAPPER_SCRIPT_MAX_BYTES: usize = 16 * 1_024;
pub const PROVIDER_UPDATE_ACTION_TOAST_MESSAGE: &str =
    "Install the update now or review provider settings.";
pub const MAINTENANCE_CAPABILITIES_CACHE_TTL: Duration = Duration::from_secs(3600);

/// `compactEnv`: drops `None` entries.
pub fn compact_env(input: &HashMap<String, Option<String>>) -> HashMap<String, String> {
    input
        .iter()
        .filter_map(|(key, value)| {
            value
                .as_ref()
                .map(|resolved| (key.clone(), resolved.clone()))
        })
        .collect()
}

/// `readCommandLookupEnv`: falls back to `{}` on any config error.
pub fn read_command_lookup_env(env: &HashMap<String, String>) -> HashMap<String, String> {
    let mut compacted: HashMap<String, Option<String>> = HashMap::new();
    for key in ["PATH", "Path", "path", "PATHEXT"] {
        compacted.insert(key.to_string(), env.get(key).cloned());
    }
    compact_env(&compacted)
}

/// `ProviderMaintenanceResolutionContext`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderMaintenanceResolutionContext {
    #[serde(rename = "binaryPath")]
    pub binary_path: String,
    #[serde(rename = "resolvedCommandPath")]
    pub resolved_command_path: String,
    #[serde(rename = "realCommandPath")]
    pub real_command_path: String,
    pub env: HashMap<String, String>,
    pub platform: String,
}

/// `PackageManagedProviderMaintenanceDefinition` (lines 87–101).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageManagedProviderMaintenanceDefinition {
    pub provider: String,
    #[serde(rename = "npmPackageName")]
    pub npm_package_name: String,
    #[serde(rename = "nativeUpdate")]
    pub native_update: Option<NativeUpdate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mise: Option<MiseProviderTool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeUpdate {
    pub args: Vec<String>,
    #[serde(
        rename = "isCommandPath",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub is_command_path: Option<bool>,
    /// The updater cannot detect installs outside `isCommandPath`, so leave those manual-only.
    #[serde(
        rename = "requiresCommandPath",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub requires_command_path: Option<bool>,
}

/// `MiseProviderTool`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiseProviderTool {
    pub tool: String,
    /// False still claims the tool's installs, but keeps them manual-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade: Option<bool>,
}

/// `NpmLatestVersionResponse` (`Schema.Struct({ version: optional(String) })`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NpmLatestVersionResponse {
    pub version: Option<String>,
}

pub fn non_empty_string(value: Option<&str>) -> Option<String> {
    let value = value?.trim_matches(|c: char| {
        matches!(
            c,
            '\u{9}'..='\u{d}'
                | '\u{20}'
                | '\u{a0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        )
    });
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn is_safe_word(word: &str, platform: &str) -> bool {
    // safeWord: win32 /^[\w./:\\@=-]+$/, else /^[\w./:@=-]+$/
    !word.is_empty()
        && word.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(character, '_' | '.' | '/' | ':' | '@' | '=' | '-')
                || (platform == "win32" && character == '\\')
        })
}

pub fn quote_shell_word(word: &str, platform: &str) -> String {
    if is_safe_word(word, platform) {
        return word.to_string();
    }
    if platform == "win32" {
        let mut doubled = String::new();
        for character in word.chars() {
            doubled.push(character);
            if matches!(character, '\'' | '\u{2018}' | '\u{2019}') {
                doubled.push(character);
            }
        }
        format!("'{doubled}'")
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

pub fn quote_update_executable(executable: &str, platform: &str) -> String {
    let quoted = quote_shell_word(executable, platform);
    // Windows terminals default to PowerShell, where a quoted executable needs &.
    if platform == "win32" && quoted != executable {
        format!("& {quoted}")
    } else {
        quoted
    }
}

/// `ProviderMaintenanceCommandAction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderMaintenanceCommandAction {
    pub command: String,
    pub executable: String,
    pub args: Vec<String>,
    #[serde(rename = "lockKey")]
    pub lock_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<HashMap<String, String>>,
    /// See `server_maintenance::ProviderMaintenanceCommandAction::unset_env`.
    #[serde(rename = "unsetEnv", default, skip_serializing_if = "Vec::is_empty")]
    pub unset_env: Vec<String>,
}

/// `ProviderMaintenanceCapabilities` (fields this part returns).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderMaintenanceCapabilities {
    pub provider: String,
    #[serde(rename = "packageName")]
    pub package_name: Option<String>,
    pub update: Option<ProviderMaintenanceCommandAction>,
    #[serde(
        rename = "latestVersion",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub latest_version: Option<Option<String>>,
    #[serde(
        rename = "lookupLatestVersion",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub lookup_latest_version: Option<()>,
    #[serde(
        rename = "installPath",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub install_path: Option<String>,
    #[serde(
        rename = "manualCommand",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub manual_command: Option<String>,
}

pub fn default_platform() -> String {
    if cfg!(target_os = "windows") {
        "win32".to_string()
    } else if cfg!(target_os = "macos") {
        "darwin".to_string()
    } else {
        "linux".to_string()
    }
}

/// `makeProviderMaintenanceCapabilities` (lines 131–166).
pub fn make_provider_maintenance_capabilities(
    input: MakeCapabilitiesInput,
) -> ProviderMaintenanceCapabilities {
    let platform = input.platform.unwrap_or_else(default_platform);
    let update = match (
        input.update_executable.as_deref(),
        input.update_lock_key.as_deref(),
    ) {
        (Some(executable), Some(lock_key)) => {
            let command = input.update_command.unwrap_or_else(|| {
                let mut parts = vec![quote_update_executable(executable, &platform)];
                for arg in &input.update_args {
                    parts.push(quote_shell_word(arg, &platform));
                }
                parts.join(" ")
            });
            Some(ProviderMaintenanceCommandAction {
                command,
                executable: executable.to_string(),
                args: input.update_args.clone(),
                lock_key: lock_key.to_string(),
                env: input.env.clone(),
                unset_env: Vec::new(),
            })
        }
        _ => None,
    };
    ProviderMaintenanceCapabilities {
        provider: input.provider,
        package_name: input.package_name,
        update,
        latest_version: input.latest_version,
        lookup_latest_version: input.has_lookup.then_some(()),
        install_path: None,
        manual_command: None,
    }
}

/// Input to `makeProviderMaintenanceCapabilities`.
pub struct MakeCapabilitiesInput {
    pub provider: String,
    pub package_name: Option<String>,
    pub update_executable: Option<String>,
    pub update_args: Vec<String>,
    pub update_lock_key: Option<String>,
    pub update_command: Option<String>,
    pub platform: Option<String>,
    pub env: Option<HashMap<String, String>>,
    pub latest_version: Option<Option<String>>,
    pub has_lookup: bool,
}

/// `makeTargetedProviderUpdateAction` (lines 168–196).
pub fn make_targeted_provider_update_action(
    capabilities: &ProviderMaintenanceCapabilities,
    version: &str,
) -> Option<ProviderMaintenanceCommandAction> {
    if !is_exact_semver(version) {
        return None;
    }
    let update = capabilities.update.as_ref()?;
    let package_name = capabilities.package_name.as_ref()?;
    if !is_global_lock_key(&update.lock_key) {
        return None;
    }
    let package_index = update
        .args
        .iter()
        .position(|arg| arg == &format!("{package_name}@latest") || arg == package_name)?;
    let mut args = update.args.clone();
    args[package_index] = format!("{package_name}@{version}");
    let previous = update.args[package_index].clone();
    let command = match update.command.rfind(&previous) {
        Some(command_index) => format!(
            "{}{package_name}@{version}{}",
            &update.command[..command_index],
            &update.command[command_index + previous.len()..]
        ),
        None => update.command.clone(),
    };
    Some(ProviderMaintenanceCommandAction {
        command,
        executable: update.executable.clone(),
        args,
        lock_key: update.lock_key.clone(),
        env: update.env.clone(),
        unset_env: update.unset_env.clone(),
    })
}

fn is_exact_semver(version: &str) -> bool {
    // /^\d+\.\d+\.\d+$/
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

fn is_global_lock_key(lock_key: &str) -> bool {
    // /^(?:npm-global:|bun-global$|pnpm-global$|vite-plus-global$|yarn-global$|volta$)/
    lock_key.starts_with("npm-global:")
        || matches!(
            lock_key,
            "bun-global" | "pnpm-global" | "vite-plus-global" | "yarn-global" | "volta"
        )
}

// pnpm 11 resolves `@latest` to the newest release older than `minimumReleaseAge`
// and exits 0, so a release advertised from the npm dist-tag would never install.
// An exact spec installs it and pnpm records it in `minimumReleaseAgeExclude`.
pub fn resolve_latest_provider_update_action(
    capabilities: &ProviderMaintenanceCapabilities,
    latest_version: Option<&str>,
) -> Option<ProviderMaintenanceCommandAction> {
    let update = capabilities.update.clone();
    if update
        .as_ref()
        .is_some_and(|update| update.lock_key == "pnpm-global")
        && let Some(latest) = latest_version
    {
        return make_targeted_provider_update_action(capabilities, latest).or(update);
    }
    update
}

/// `makeManualOnlyProviderMaintenanceCapabilities` (lines 210–231).
pub fn make_manual_only_provider_maintenance_capabilities(
    input: ManualOnlyInput,
) -> ProviderMaintenanceCapabilities {
    let mut capabilities = make_provider_maintenance_capabilities(MakeCapabilitiesInput {
        provider: input.provider,
        package_name: input.package_name,
        update_executable: None,
        update_args: Vec::new(),
        update_lock_key: None,
        update_command: None,
        platform: None,
        env: None,
        latest_version: input.has_lookup.then_some(None),
        has_lookup: input.has_lookup,
    });
    capabilities.install_path = input.install_path;
    capabilities.manual_command = input.manual_command;
    capabilities
}

pub struct ManualOnlyInput {
    pub provider: String,
    pub package_name: Option<String>,
    pub install_path: Option<String>,
    pub has_lookup: bool,
    pub manual_command: Option<String>,
}

pub fn normalize_command_path(command_path: &str) -> String {
    command_path.replace('\\', "/").to_lowercase()
}

/**
 * Vite+ shims live in `<VP_HOME>/bin`: `~/.vite-plus` by default,
 * `~/.local/share/vite-plus` with the XDG layout, and `%LOCALAPPDATA%\vite-plus`
 * on Windows. Defined here for part-2 reuse.
 */
pub fn is_vite_plus_global_command_path(command_path: &str) -> bool {
    let normalized = normalize_command_path(command_path);
    normalized.contains("/.vite-plus/bin/")
        || normalized.contains("/.local/share/vite-plus/bin/")
        || normalized.contains("/appdata/local/vite-plus/bin/")
}

pub fn is_bun_global_command_path(command_path: &str) -> bool {
    normalize_command_path(command_path).contains("/.bun/bin/")
}

pub fn is_yarn_global_command_path(command_path: &str) -> bool {
    // /\/yarn\/(?:data\/)?global\/node_modules\//
    let normalized = normalize_command_path(command_path);
    normalized.contains("/yarn/global/node_modules/")
        || normalized.contains("/yarn/data/global/node_modules/")
}

/**
 * Paths mise owns. npm globals under mise's own Node belong to npm, which proves their prefix.
 * A command wrapper is a symlink to the `mise` binary, which dispatches on argv[0].
 */
pub fn is_mise_command_path(command_path: &str, env: &HashMap<String, String>) -> bool {
    let normalized = normalize_command_path(command_path);
    let dir = |root: Option<&String>, segments: &[&str]| -> Option<String> {
        root.map(|root| {
            let mut parts = vec![
                normalize_command_path(root)
                    .trim_end_matches('/')
                    .to_string(),
            ];
            parts.extend(segments.iter().map(|segment| (*segment).to_string()));
            parts.join("/")
        })
    };
    let install_roots = [
        dir(env.get("MISE_DATA_DIR"), &["installs"]),
        dir(env.get("MISE_DATA_DIR"), &["i"]),
        dir(env.get("MISE_SYSTEM_DATA_DIR"), &["installs"]),
        dir(env.get("MISE_INSTALLS_DIR"), &[]),
        dir(env.get("MISE_INSTALL_STORE_DIR"), &[]),
        dir(env.get("MISE_SYSTEM_INSTALLS_DIR"), &[]),
    ];
    let other_roots = [
        dir(env.get("MISE_DATA_DIR"), &["shims"]),
        dir(env.get("MISE_DATA_DIR"), &["command-wrappers"]),
        dir(env.get("MISE_SYSTEM_DATA_DIR"), &["shims"]),
    ];
    let under = |root: &Option<String>| -> bool {
        root.as_ref()
            .is_some_and(|root| normalized.starts_with(&format!("{root}/")))
    };
    (normalized.contains("/mise/installs/") && !normalized.contains("/mise/installs/node/"))
        || normalized.contains("/mise/shims/")
        || normalized.contains("/mise/command-wrappers/")
        || install_roots
            .iter()
            .any(|root| under(root) && !under(&dir(root.as_ref(), &["node"])))
        || other_roots.iter().any(under)
}

/// A mise shim or command wrapper is a link to mise itself, wherever mise keeps its data.
pub fn is_mise_executable_path(command_path: &str) -> bool {
    let normalized = normalize_command_path(command_path);
    let base = normalized.rsplit('/').next().unwrap_or("");
    base == "mise" || base == "mise.exe"
}

/// The Nix store is read-only, so no updater can replace a CLI that lives there.
pub fn is_nix_store_command_path(command_path: &str) -> bool {
    normalize_command_path(command_path).starts_with("/nix/store/")
}

/// `winGetClaudeCommandPath` (lines 299–300).
pub fn is_winget_claude_command_path(command_path: &str) -> bool {
    let normalized = normalize_command_path(command_path);
    // ^[a-z]:\/(?:users\/[^/]+\/appdata\/local\/microsoft|program files(?: \(x86\))?)\/winget\/(?:links|packages\/anthropic\.claudecode_[^/]+)\/claude\.exe$
    let Some((drive, rest)) = normalized.split_once(":/") else {
        return false;
    };
    if drive.len() != 1 || !drive.starts_with(|c: char| c.is_ascii_lowercase()) {
        return false;
    }
    let Some(after_microsoft) = strip_prefix_case_insensitive(rest, "users/") else {
        // Program Files branch.
        let Some(after_program_files) = strip_prefix_case_insensitive(rest, "program files") else {
            return false;
        };
        let after_program_files = after_program_files
            .strip_prefix(" (x86)")
            .unwrap_or(after_program_files);
        return is_winget_tail(after_program_files);
    };
    let Some(user_end) = after_microsoft.find('/') else {
        return false;
    };
    let after_user = &after_microsoft[user_end + 1..];
    let Some(after_appdata) = strip_prefix_case_insensitive(after_user, "appdata/local/microsoft")
    else {
        return false;
    };
    is_winget_tail(after_appdata)
}

fn strip_prefix_case_insensitive<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    if value.len() >= prefix.len() && value[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&value[prefix.len()..])
    } else {
        None
    }
}

fn is_winget_tail(rest: &str) -> bool {
    let Some(after_winget) = strip_prefix_case_insensitive(rest, "/winget/") else {
        return false;
    };
    if let Some(after_links) = strip_prefix_case_insensitive(after_winget, "links/") {
        return after_links.eq_ignore_ascii_case("claude.exe");
    }
    let Some(after_packages) =
        strip_prefix_case_insensitive(after_winget, "packages/anthropic.claudecode_")
    else {
        return false;
    };
    let Some(end) = after_packages.find('/') else {
        return false;
    };
    if end == 0 {
        return false;
    }
    after_packages[end + 1..].eq_ignore_ascii_case("claude.exe")
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS shell-word / targeted-update cases (part-1 slice)
    #[test]
    fn shell_words_quote_only_when_needed() {
        assert_eq!(quote_shell_word("codex", "linux"), "codex");
        assert_eq!(
            quote_shell_word("/usr/local/bin/codex", "linux"),
            "/usr/local/bin/codex"
        );
        assert_eq!(quote_shell_word("my tool", "linux"), "'my tool'");
        assert_eq!(quote_shell_word("a'b", "linux"), r#"'a'\''b'"#);
        assert_eq!(quote_shell_word("a'b", "win32"), "'a''b'");
        assert_eq!(
            quote_shell_word("a\u{2019}b", "win32"),
            "'a\u{2019}\u{2019}b'"
        );
        assert_eq!(
            quote_shell_word(r"C:\Tools\codex.exe", "win32"),
            r"C:\Tools\codex.exe"
        );
        assert_eq!(
            quote_shell_word(r"C:\Tools\codex.exe", "linux"),
            r"'C:\Tools\codex.exe'"
        );
        assert_eq!(
            quote_update_executable(r"C:\My Tools\codex.exe", "win32"),
            r"& 'C:\My Tools\codex.exe'"
        );
        assert_eq!(quote_update_executable("codex", "win32"), "codex");
    }

    #[test]
    fn targeted_update_pins_exact_versions_for_global_lock_keys() {
        let capabilities = make_provider_maintenance_capabilities(MakeCapabilitiesInput {
            provider: "codex".to_string(),
            package_name: Some("@openai/codex".to_string()),
            update_executable: Some("pnpm".to_string()),
            update_args: vec![
                "add".to_string(),
                "--global".to_string(),
                "@openai/codex@latest".to_string(),
            ],
            update_lock_key: Some("pnpm-global".to_string()),
            update_command: None,
            platform: Some("linux".to_string()),
            env: None,
            latest_version: None,
            has_lookup: false,
        });
        let action = make_targeted_provider_update_action(&capabilities, "1.2.3").expect("action");
        assert_eq!(action.args[2], "@openai/codex@1.2.3");
        assert!(
            action.command.contains("@openai/codex@1.2.3"),
            "{}",
            action.command
        );
        assert_eq!(
            make_targeted_provider_update_action(&capabilities, "1.2"),
            None
        );
        // pnpm resolves @latest via latestVersion pinning.
        let resolved =
            resolve_latest_provider_update_action(&capabilities, Some("1.2.3")).expect("resolved");
        assert_eq!(resolved.args[2], "@openai/codex@1.2.3");
        // Non-pnpm lock keys keep the built command untouched.
        let mut other = capabilities.clone();
        other.update.as_mut().expect("update").lock_key = "npm-global:".to_string();
        other.update.as_mut().expect("update").lock_key = "npm-global:hero".to_string();
        assert_eq!(
            resolve_latest_provider_update_action(&other, Some("1.2.3"))
                .expect("resolved")
                .args[2],
            "@openai/codex@latest"
        );
    }

    #[test]
    fn capabilities_and_manual_only_shapes() {
        let capabilities = make_provider_maintenance_capabilities(MakeCapabilitiesInput {
            provider: "claude-code".to_string(),
            package_name: None,
            update_executable: None,
            update_args: Vec::new(),
            update_lock_key: Some("native".to_string()),
            update_command: None,
            platform: Some("linux".to_string()),
            env: None,
            latest_version: Some(Some("2.0.1".to_string())),
            has_lookup: false,
        });
        assert_eq!(capabilities.update, None);
        assert_eq!(capabilities.latest_version, Some(Some("2.0.1".to_string())));
        assert_eq!(capabilities.lookup_latest_version, None);

        let manual = make_manual_only_provider_maintenance_capabilities(ManualOnlyInput {
            provider: "codex".to_string(),
            package_name: Some("@openai/codex".to_string()),
            install_path: Some("/opt/codex".to_string()),
            has_lookup: true,
            manual_command: Some("npm i -g @openai/codex@latest".to_string()),
        });
        assert_eq!(manual.update, None);
        assert_eq!(manual.latest_version, Some(None));
        assert_eq!(manual.lookup_latest_version, Some(()));
        assert_eq!(manual.install_path.as_deref(), Some("/opt/codex"));
        assert_eq!(
            manual.manual_command.as_deref(),
            Some("npm i -g @openai/codex@latest")
        );
    }

    #[test]
    fn constants_env_and_global_path_predicates() {
        assert_eq!(LATEST_VERSION_TIMEOUT_MS, 4_000);
        assert_eq!(PROBE_TIMEOUT_MS, 10_000);
        assert_eq!(PROBE_MAX_BYTES, 262_144);
        assert_eq!(WRAPPER_SCRIPT_MAX_BYTES, 16_384);
        assert_eq!(
            PROVIDER_UPDATE_ACTION_TOAST_MESSAGE,
            "Install the update now or review provider settings."
        );
        assert_eq!(
            MAINTENANCE_CAPABILITIES_CACHE_TTL,
            Duration::from_secs(3600)
        );

        let mut env: HashMap<String, Option<String>> = HashMap::new();
        env.insert("PATH".to_string(), Some("/usr/bin".to_string()));
        env.insert("Path".to_string(), None);
        let compacted = compact_env(&env);
        assert_eq!(compacted.get("PATH").map(String::as_str), Some("/usr/bin"));
        assert!(!compacted.contains_key("Path"));
        let source: HashMap<String, String> =
            HashMap::from([("PATH".to_string(), "/usr/bin".to_string())]);
        assert_eq!(read_command_lookup_env(&source).len(), 1);
        assert!(read_command_lookup_env(&HashMap::new()).is_empty());
        assert_eq!(
            non_empty_string(Some("  padded  ")).as_deref(),
            Some("padded")
        );
        assert_eq!(non_empty_string(Some("  ")), None);
        assert_eq!(non_empty_string(None), None);

        assert!(is_vite_plus_global_command_path(
            "/home/u/.vite-plus/bin/vp"
        ));
        assert!(is_vite_plus_global_command_path(
            "/home/u/.local/share/vite-plus/bin/vp"
        ));
        assert!(is_vite_plus_global_command_path(
            r"C:\Users\u\AppData\Local\vite-plus\bin\vp.exe"
        ));
        assert!(!is_vite_plus_global_command_path("/home/u/bin/vp"));
        assert!(is_bun_global_command_path("/home/u/.bun/bin/bun"));
        assert!(is_yarn_global_command_path(
            "/opt/yarn/global/node_modules/.bin/yarn"
        ));
        assert!(is_yarn_global_command_path(
            "/opt/yarn/data/global/node_modules/yarn"
        ));
        assert!(is_nix_store_command_path("/nix/store/abc-codex/bin/codex"));
        assert!(!is_nix_store_command_path("/usr/bin/codex"));
        assert!(is_winget_claude_command_path(
            r"C:\Users\u\AppData\Local\Microsoft\WinGet\Links\claude.exe"
        ));
        assert!(is_winget_claude_command_path(
            r"C:\Users\u\AppData\Local\Microsoft\WinGet\Packages\Anthropic.ClaudeCode_1.0\claude.exe"
        ));
        assert!(!is_winget_claude_command_path(
            r"C:\Users\u\AppData\Local\Microsoft\WinGet\Links\codex.exe"
        ));
        assert!(!is_winget_claude_command_path(
            "C:/Users/u/AppData/Local/Microsoft/WinGet/Links/claude.exe.bak"
        ));
    }

    #[test]
    fn mise_path_detection_covers_owned_and_env_roots() {
        let env: HashMap<String, String> =
            HashMap::from([("MISE_DATA_DIR".to_string(), "/data/mise".to_string())]);
        assert!(is_mise_command_path(
            "/home/u/.local/share/mise/installs/codex/1/bin/codex",
            &env
        ));
        assert!(!is_mise_command_path(
            "/data/mise/installs/node/20/bin/node",
            &env
        ));
        assert!(is_mise_command_path("/data/mise/shims/codex", &env));
        assert!(is_mise_command_path("/data/mise/i/codex/1/bin/codex", &env));
        assert!(!is_mise_command_path("/usr/local/bin/codex", &env));
        assert!(is_mise_executable_path("/usr/bin/mise"));
        assert!(is_mise_executable_path(r"C:\Tools\mise.exe"));
        assert!(!is_mise_executable_path("/usr/bin/mise-tools"));
        assert_eq!(
            normalize_command_path(r"C:\Tools\Codex.EXE"),
            "c:/tools/codex.exe"
        );
    }
}
