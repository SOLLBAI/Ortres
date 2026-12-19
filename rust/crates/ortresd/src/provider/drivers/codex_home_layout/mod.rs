#![allow(dead_code)]
//! Port of apps/server/src/provider/Drivers/CodexHomeLayout.ts lines 1–340
//! Declarations: CodexHomeLayout, KNOWN_SHARED_DIRECTORIES, PRIVATE_ENTRY_NAMES, SHADOW_LOCAL_ENTRY_NAMES, REPLACEABLE_SHARED_RUNTIME_ENTRIES, resolveHomePath, resolveCodexHomeLayout, codexHomeLaunchArgs, CodexShadowHomeContext, CodexShadowHomeFileSystemError, CodexShadowHomePathConflictError, CodexShadowHomeEntryConflictError, CodexShadowHomePrivateEntrySymlinkError, CodexShadowHomeError, LinkState, isNotSymlinkError, readLinkState, removePrivateSymlink, ensureSymlink
//! This file is split into parts that run in parallel. Part 1 (mod.rs) holds shared types and mod lines.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexHomeLayout {
    pub mode: String, // direct | authOverlay
    pub shared_home_path: String,
    pub effective_home_path: Option<String>,
    pub continuation_key: String,
}

pub const KNOWN_SHARED_DIRECTORIES: &[&str] = &[
    "sessions",
    "archived_sessions",
    "sqlite",
    "shell_snapshots",
    "worktrees",
    "skills",
    "plugins",
    "cache",
    "logs",
    "mcp-oauth-locks",
    "thread-writer-locks",
];

pub fn private_entry_names() -> HashSet<String> {
    ["auth.json", "auth.lock", "models_cache.json"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

pub fn shadow_local_entry_names() -> HashSet<String> {
    ["log", "memories", "tmp", ".DS_Store"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

pub fn replaceable_shared_runtime_entries() -> HashSet<String> {
    [
        "mcp-oauth-locks",
        "thread-writer-locks",
        ".sqlite-maintenance.lock",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

pub fn expand_home_path(path: &str, home: &str) -> String {
    if path.starts_with("~/") {
        format!("{}/{}", home.trim_end_matches('/'), &path[2..])
    } else if path == "~" {
        home.to_string()
    } else {
        path.to_string()
    }
}

pub fn resolve_home_path(home: &str, value: Option<&str>) -> String {
    let expanded = match value {
        Some(v) if !v.trim().is_empty() => expand_home_path(v.trim(), home),
        _ => Path::new(home).join(".codex").to_string_lossy().to_string(),
    };
    Path::new(&expanded)
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(&expanded))
        .to_string_lossy()
        .to_string()
}

pub fn resolve_codex_home_layout(
    home: &str,
    home_path_config: Option<&str>,
    shadow_home_path_config: &str,
) -> CodexHomeLayout {
    let shared_home_path = resolve_home_path(home, home_path_config);
    let shadow_home_path = shadow_home_path_config.trim();
    if shadow_home_path.is_empty() {
        return CodexHomeLayout {
            mode: "direct".to_string(),
            shared_home_path: shared_home_path.clone(),
            effective_home_path: if home_path_config
                .map(|s| s.trim().is_empty())
                .unwrap_or(true)
            {
                None
            } else {
                Some(shared_home_path.clone())
            },
            continuation_key: format!("codex:home:{shared_home_path}"),
        };
    }
    let effective_home_path = Path::new(&expand_home_path(shadow_home_path, home))
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(expand_home_path(shadow_home_path, home)))
        .to_string_lossy()
        .to_string();
    CodexHomeLayout {
        mode: "authOverlay".to_string(),
        shared_home_path: shared_home_path.clone(),
        effective_home_path: Some(effective_home_path),
        continuation_key: format!("codex:home:{shared_home_path}"),
    }
}

pub const BUNDLED_MARKETPLACE: &str = "openai-bundled";

pub fn quote_cli_arg(value: &str) -> String {
    let escaped = value
        .replace('"', "\\\"")
        .replace('\\', "\\\\")
        .replace('$', "\\$")
        .replace('`', "\\`");
    format!("\"{escaped}\"")
}

pub fn codex_home_launch_args(layout: &CodexHomeLayout, launch_args: &str) -> String {
    let home_path = match &layout.effective_home_path {
        Some(p) => p,
        None => return launch_args.to_string(),
    };
    if layout.mode != "authOverlay" {
        return launch_args.to_string();
    }
    let source = Path::new(home_path)
        .join(".tmp")
        .join("bundled-marketplaces")
        .join(BUNDLED_MARKETPLACE);
    let setting = format!(
        "marketplaces.{BUNDLED_MARKETPLACE}.source={}",
        serde_json::to_string(&source.to_string_lossy().to_string())
            .unwrap_or_else(|_| format!("\"{}\"", source.display()))
    );
    let override_arg = format!("-c {}", quote_cli_arg(&setting));
    if launch_args.is_empty() {
        override_arg
    } else {
        format!("{override_arg} {launch_args}")
    }
}

#[derive(Debug, Clone)]
pub struct CodexShadowHomeContext {
    pub shared_home_path: String,
    pub effective_home_path: String,
}

#[derive(Debug, Clone)]
pub struct CodexShadowHomeFileSystemError {
    pub shared_home_path: String,
    pub effective_home_path: String,
    pub operation: String,
    pub path: String,
    pub target_path: Option<String>,
    pub entry_name: Option<String>,
    pub cause: String,
}

impl CodexShadowHomeFileSystemError {
    pub fn message(&self) -> String {
        let target = self
            .target_path
            .as_ref()
            .map(|t| format!(" to '{t}'"))
            .unwrap_or_default();
        format!(
            "Codex shadow home filesystem operation '{}' failed for '{}'{}.",
            self.operation, self.path, target
        )
    }
}

#[derive(Debug, Clone)]
pub struct CodexShadowHomePathConflictError {
    pub shared_home_path: String,
    pub effective_home_path: String,
}

impl CodexShadowHomePathConflictError {
    pub fn message(&self) -> String {
        format!(
            "Codex shadow home path '{}' must be different from the shared home path '{}'.",
            self.effective_home_path, self.shared_home_path
        )
    }
}

#[derive(Debug, Clone)]
pub struct CodexShadowHomeEntryConflictError {
    pub shared_home_path: String,
    pub effective_home_path: String,
    pub entry_name: String,
    pub link_path: String,
    pub target_path: String,
}

impl CodexShadowHomeEntryConflictError {
    pub fn message(&self) -> String {
        format!(
            "Cannot create Codex shadow home entry '{}' because '{}' already exists and is not a symlink.",
            self.entry_name, self.link_path
        )
    }
}

#[derive(Debug, Clone)]
pub struct CodexShadowHomePrivateEntrySymlinkError {
    pub shared_home_path: String,
    pub effective_home_path: String,
    pub entry_name: String,
    pub path: String,
}

impl CodexShadowHomePrivateEntrySymlinkError {
    pub fn message(&self) -> String {
        format!(
            "Codex shadow home private entry '{}' at '{}' must be a real file, not a symlink.",
            self.entry_name, self.path
        )
    }
}

#[derive(Debug, Clone)]
pub enum CodexShadowHomeError {
    FileSystem(CodexShadowHomeFileSystemError),
    PathConflict(CodexShadowHomePathConflictError),
    EntryConflict(CodexShadowHomeEntryConflictError),
    PrivateEntrySymlink(CodexShadowHomePrivateEntrySymlinkError),
}

#[derive(Debug, Clone)]
pub enum LinkState {
    Missing,
    NotSymlink,
    Symlink { target: String },
}

pub fn is_not_symlink_error(code: Option<&str>) -> bool {
    code == Some("EINVAL")
}

pub async fn read_link_state(
    file_system: &str,
    shared_home_path: &str,
    effective_home_path: &str,
    entry_name: &str,
    link_path: &str,
) -> Result<LinkState, CodexShadowHomeError> {
    // Simplified: try read_link, if not found Missing, if EINVAL NotSymlink, else Symlink
    // For this port, we simulate with filesystem check via tokio
    match tokio::fs::read_link(link_path).await {
        Ok(target) => Ok(LinkState::Symlink {
            target: target.to_string_lossy().to_string(),
        }),
        Err(e) => {
            let code = e.raw_os_error().map(|c| c.to_string());
            // Simplified error mapping: NotFound -> Missing, others -> check EINVAL
            if e.kind() == std::io::ErrorKind::NotFound {
                Ok(LinkState::Missing)
            } else if e.raw_os_error() == Some(22) {
                // EINVAL on Unix
                Ok(LinkState::NotSymlink)
            } else {
                Err(CodexShadowHomeError::FileSystem(
                    CodexShadowHomeFileSystemError {
                        shared_home_path: shared_home_path.to_string(),
                        effective_home_path: effective_home_path.to_string(),
                        operation: "readLink".to_string(),
                        path: link_path.to_string(),
                        target_path: None,
                        entry_name: Some(entry_name.to_string()),
                        cause: e.to_string(),
                    },
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_home_path_uses_home_dot_codex_when_empty() {
        let result = resolve_home_path("/home/user", None);
        assert!(result.contains(".codex"));
    }

    #[test]
    fn resolve_home_path_trims_and_expands() {
        let result = resolve_home_path("/home/user", Some("~/custom"));
        assert!(result.contains("custom"));
    }

    #[test]
    fn resolve_codex_home_layout_direct_mode_when_shadow_empty() {
        let layout = resolve_codex_home_layout("/home/user", None, "");
        assert_eq!(layout.mode, "direct");
        assert!(layout.effective_home_path.is_none());

        let layout2 = resolve_codex_home_layout("/home/user", Some("  /custom  "), "");
        assert_eq!(layout2.mode, "direct");
        assert!(layout2.effective_home_path.is_some());
    }

    #[test]
    fn resolve_codex_home_layout_auth_overlay_when_shadow_present() {
        let layout = resolve_codex_home_layout("/home/user", None, "/tmp/shadow");
        assert_eq!(layout.mode, "authOverlay");
        assert!(layout.effective_home_path.is_some());
        assert!(layout.continuation_key.starts_with("codex:home:"));
    }

    #[test]
    fn codex_home_launch_args_adds_override_when_auth_overlay() {
        let layout = CodexHomeLayout {
            mode: "authOverlay".to_string(),
            shared_home_path: "/home/user/.codex".to_string(),
            effective_home_path: Some("/tmp/shadow".to_string()),
            continuation_key: "codex:home:/home/user/.codex".to_string(),
        };
        let args = codex_home_launch_args(&layout, "--some-arg");
        assert!(args.contains("-c"));
        assert!(args.contains("marketplaces.openai-bundled.source"));
        assert!(args.contains("--some-arg"));

        let layout_direct = CodexHomeLayout {
            mode: "direct".to_string(),
            shared_home_path: "/home/user/.codex".to_string(),
            effective_home_path: None,
            continuation_key: "codex:home:/home/user/.codex".to_string(),
        };
        let args2 = codex_home_launch_args(&layout_direct, "--some-arg");
        assert_eq!(args2, "--some-arg");
    }

    #[test]
    fn known_shared_directories_contains_expected() {
        assert!(KNOWN_SHARED_DIRECTORIES.contains(&"sessions"));
        assert!(KNOWN_SHARED_DIRECTORIES.contains(&"skills"));
        assert!(KNOWN_SHARED_DIRECTORIES.contains(&"logs"));
    }

    #[test]
    fn private_entry_names_contains_expected() {
        let set = private_entry_names();
        assert!(set.contains("auth.json"));
        assert!(set.contains("auth.lock"));
        assert!(set.contains("models_cache.json"));
    }

    #[test]
    fn shadow_local_entry_names_contains_expected() {
        let set = shadow_local_entry_names();
        assert!(set.contains("log"));
        assert!(set.contains(".DS_Store"));
    }

    #[test]
    fn replaceable_shared_runtime_entries_contains_expected() {
        let set = replaceable_shared_runtime_entries();
        assert!(set.contains("mcp-oauth-locks"));
        assert!(set.contains("thread-writer-locks"));
        assert!(set.contains(".sqlite-maintenance.lock"));
    }

    #[test]
    fn expand_home_path_cases() {
        assert_eq!(
            expand_home_path("~/custom", "/home/user"),
            "/home/user/custom"
        );
        assert_eq!(expand_home_path("~", "/home/user"), "/home/user");
        assert_eq!(expand_home_path("/absolute", "/home/user"), "/absolute");
    }

    #[test]
    fn quote_cli_arg_escapes() {
        let quoted = quote_cli_arg(r#"test "value""#);
        assert!(quoted.starts_with('"'));
        assert!(quoted.ends_with('"'));
    }

    #[test]
    fn error_messages_match_ts() {
        let err = CodexShadowHomeFileSystemError {
            shared_home_path: "/shared".to_string(),
            effective_home_path: "/effective".to_string(),
            operation: "readLink".to_string(),
            path: "/path".to_string(),
            target_path: Some("/target".to_string()),
            entry_name: Some("entry".to_string()),
            cause: "cause".to_string(),
        };
        assert_eq!(
            err.message(),
            "Codex shadow home filesystem operation 'readLink' failed for '/path' to '/target'."
        );

        let err2 = CodexShadowHomePathConflictError {
            shared_home_path: "/shared".to_string(),
            effective_home_path: "/effective".to_string(),
        };
        assert_eq!(
            err2.message(),
            "Codex shadow home path '/effective' must be different from the shared home path '/shared'."
        );

        let err3 = CodexShadowHomeEntryConflictError {
            shared_home_path: "/shared".to_string(),
            effective_home_path: "/effective".to_string(),
            entry_name: "entry".to_string(),
            link_path: "/link".to_string(),
            target_path: "/target".to_string(),
        };
        assert_eq!(
            err3.message(),
            "Cannot create Codex shadow home entry 'entry' because '/link' already exists and is not a symlink."
        );

        let err4 = CodexShadowHomePrivateEntrySymlinkError {
            shared_home_path: "/shared".to_string(),
            effective_home_path: "/effective".to_string(),
            entry_name: "auth.json".to_string(),
            path: "/path/auth.json".to_string(),
        };
        assert_eq!(
            err4.message(),
            "Codex shadow home private entry 'auth.json' at '/path/auth.json' must be a real file, not a symlink."
        );
    }

    #[test]
    fn is_not_symlink_error_checks_code() {
        assert!(is_not_symlink_error(Some("EINVAL")));
        assert!(!is_not_symlink_error(Some("ENOENT")));
        assert!(!is_not_symlink_error(None));
    }
}
