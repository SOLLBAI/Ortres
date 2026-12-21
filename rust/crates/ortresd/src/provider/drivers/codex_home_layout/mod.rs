#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/provider/Drivers/CodexHomeLayout.ts` lines 1-340.

#[path = "ensure_shadow_auth_is_private.rs"]
pub mod ensure_shadow_auth_is_private;

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use ortres_paths::expand_home_path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexHomeMode {
    Direct,
    AuthOverlay,
}

impl CodexHomeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::AuthOverlay => "authOverlay",
        }
    }
}

/// `CodexSettings` fields read by this part.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexSettings {
    pub home_path: String,
    pub shadow_home_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexHomeLayout {
    pub mode: CodexHomeMode,
    pub shared_home_path: String,
    pub effective_home_path: Option<String>,
    pub continuation_key: String,
}

pub const KNOWN_SHARED_DIRECTORIES: [&str; 11] = [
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

pub const PRIVATE_ENTRY_NAMES: [&str; 3] = ["auth.json", "auth.lock", "models_cache.json"];
pub const SHADOW_LOCAL_ENTRY_NAMES: [&str; 4] = ["log", "memories", "tmp", ".DS_Store"];
pub const REPLACEABLE_SHARED_RUNTIME_ENTRIES: [&str; 3] = [
    "mcp-oauth-locks",
    "thread-writer-locks",
    ".sqlite-maintenance.lock",
];

const BUNDLED_MARKETPLACE: &str = "openai-bundled";

fn resolve_path(value: &str) -> String {
    std::path::absolute(Path::new(value))
        .unwrap_or_else(|_| PathBuf::from(value))
        .to_string_lossy()
        .into_owned()
}

fn join_path(parts: &[&str]) -> String {
    let mut path = PathBuf::new();
    for part in parts {
        path.push(part);
    }
    path.to_string_lossy().into_owned()
}

fn resolve_home_path(home: &str, value: &str) -> String {
    let expanded = if !value.trim().is_empty() {
        expand_home_path(value, home)
    } else {
        join_path(&[home, ".codex"])
    };
    resolve_path(&expanded)
}

pub fn resolve_codex_home_layout(settings: &CodexSettings, home: &str) -> CodexHomeLayout {
    let shared_home_path = resolve_home_path(home, &settings.home_path);
    let shadow_home_path = settings.shadow_home_path.trim();
    if shadow_home_path.is_empty() {
        return CodexHomeLayout {
            mode: CodexHomeMode::Direct,
            shared_home_path: shared_home_path.clone(),
            effective_home_path: (!settings.home_path.trim().is_empty())
                .then(|| shared_home_path.clone()),
            continuation_key: format!("codex:home:{shared_home_path}"),
        };
    }
    let effective_home_path = resolve_path(&expand_home_path(shadow_home_path, home));
    CodexHomeLayout {
        mode: CodexHomeMode::AuthOverlay,
        shared_home_path: shared_home_path.clone(),
        effective_home_path: Some(effective_home_path),
        continuation_key: format!("codex:home:{shared_home_path}"),
    }
}

fn quote_cli_arg(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for character in value.chars() {
        if matches!(character, '"' | '\\' | '$' | '`') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
}

pub fn codex_home_launch_args(layout: &CodexHomeLayout, launch_args: &str) -> String {
    let Some(home_path) = layout.effective_home_path.as_deref() else {
        return launch_args.to_owned();
    };
    if layout.mode != CodexHomeMode::AuthOverlay {
        return launch_args.to_owned();
    }
    let source = join_path(&[
        home_path,
        ".tmp",
        "bundled-marketplaces",
        BUNDLED_MARKETPLACE,
    ]);
    let json_source = serde_json::to_string(&source).unwrap_or_else(|_| format!("\"{source}\""));
    let setting = format!("marketplaces.{BUNDLED_MARKETPLACE}.source={json_source}");
    let override_arg = format!("-c {}", quote_cli_arg(&setting));
    if launch_args.is_empty() {
        override_arg
    } else {
        format!("{override_arg} {launch_args}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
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
            .as_deref()
            .map(|target| format!(" to '{target}'"))
            .unwrap_or_default();
        format!(
            "Codex shadow home filesystem operation '{}' failed for '{}'{target}.",
            self.operation, self.path
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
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

#[derive(Debug, Clone, PartialEq, Eq)]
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

#[derive(Debug, Clone, PartialEq, Eq)]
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexShadowHomeError {
    FileSystem(CodexShadowHomeFileSystemError),
    PathConflict(CodexShadowHomePathConflictError),
    EntryConflict(CodexShadowHomeEntryConflictError),
    PrivateEntrySymlink(CodexShadowHomePrivateEntrySymlinkError),
}

impl CodexShadowHomeError {
    pub fn message(&self) -> String {
        match self {
            Self::FileSystem(error) => error.message(),
            Self::PathConflict(error) => error.message(),
            Self::EntryConflict(error) => error.message(),
            Self::PrivateEntrySymlink(error) => error.message(),
        }
    }
}

impl fmt::Display for CodexShadowHomeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for CodexShadowHomeError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkState {
    Missing,
    NotSymlink,
    Symlink { target: String },
}

fn is_not_symlink_error(error: &io::Error) -> bool {
    let not_symlink =
        error.kind() == io::ErrorKind::InvalidInput || error.raw_os_error() == Some(22);
    #[cfg(windows)]
    let not_symlink = not_symlink || error.raw_os_error() == Some(4390);
    not_symlink
}

struct ShadowInput<'a> {
    shared_home_path: &'a str,
    effective_home_path: &'a str,
}

fn filesystem_error(
    input: &ShadowInput<'_>,
    operation: &str,
    path: &str,
    target_path: Option<&str>,
    entry_name: Option<&str>,
    cause: &io::Error,
) -> CodexShadowHomeError {
    CodexShadowHomeError::FileSystem(CodexShadowHomeFileSystemError {
        shared_home_path: input.shared_home_path.to_owned(),
        effective_home_path: input.effective_home_path.to_owned(),
        operation: operation.to_owned(),
        path: path.to_owned(),
        target_path: target_path.map(str::to_owned),
        entry_name: entry_name.map(str::to_owned),
        cause: cause.to_string(),
    })
}

fn read_link_state(
    input: &ShadowInput<'_>,
    entry_name: &str,
    link_path: &str,
) -> Result<LinkState, CodexShadowHomeError> {
    match fs::read_link(link_path) {
        Ok(target) => Ok(LinkState::Symlink {
            target: target.to_string_lossy().into_owned(),
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(LinkState::Missing),
        Err(error) if is_not_symlink_error(&error) => Ok(LinkState::NotSymlink),
        Err(error) => Err(filesystem_error(
            input,
            "readLink",
            link_path,
            None,
            Some(entry_name),
            &error,
        )),
    }
}

fn remove_path(path: &Path) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

fn create_symlink(target: &Path, link: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        let is_directory = fs::metadata(target)
            .map(|meta| meta.is_dir())
            .unwrap_or(false);
        if is_directory {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, link);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "symlinks are not supported",
        ))
    }
}

fn remove_private_symlink(
    input: &ShadowInput<'_>,
    entry_name: &str,
) -> Result<(), CodexShadowHomeError> {
    let private_path = join_path(&[input.effective_home_path, entry_name]);
    if read_link_state(input, entry_name, &private_path)? == LinkState::Missing {
        return Ok(());
    }
    match fs::symlink_metadata(&private_path) {
        Ok(metadata) if metadata.file_type().is_symlink() => remove_path(Path::new(&private_path))
            .map_err(|error| {
                filesystem_error(
                    input,
                    "remove",
                    &private_path,
                    None,
                    Some(entry_name),
                    &error,
                )
            }),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(filesystem_error(
            input,
            "readLink",
            &private_path,
            None,
            Some(entry_name),
            &error,
        )),
    }
}

fn ensure_symlink(input: &ShadowInput<'_>, entry_name: &str) -> Result<(), CodexShadowHomeError> {
    let target = join_path(&[input.shared_home_path, entry_name]);
    let link = join_path(&[input.effective_home_path, entry_name]);
    let state = read_link_state(input, entry_name, &link)?;

    let create_link = || {
        create_symlink(Path::new(&target), Path::new(&link)).map_err(|error| {
            filesystem_error(
                input,
                "symlink",
                &link,
                Some(&target),
                Some(entry_name),
                &error,
            )
        })
    };

    match state {
        LinkState::NotSymlink => {
            if !REPLACEABLE_SHARED_RUNTIME_ENTRIES.contains(&entry_name) {
                return Err(CodexShadowHomeError::EntryConflict(
                    CodexShadowHomeEntryConflictError {
                        shared_home_path: input.shared_home_path.to_owned(),
                        effective_home_path: input.effective_home_path.to_owned(),
                        entry_name: entry_name.to_owned(),
                        link_path: link,
                        target_path: target,
                    },
                ));
            }
            if entry_name == "thread-writer-locks" {
                let names = fs::read_dir(&link).map_err(|error| {
                    filesystem_error(
                        input,
                        "readDirectory",
                        &link,
                        None,
                        Some(entry_name),
                        &error,
                    )
                })?;
                let has_lock = names.flatten().any(|entry| {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    name.ends_with(".lock") && name != ".coordination.lock"
                });
                if has_lock {
                    return Ok(());
                }
            }
            remove_path(Path::new(&link)).map_err(|error| {
                filesystem_error(input, "remove", &link, None, Some(entry_name), &error)
            })?;
            create_link()
        }
        LinkState::Missing => create_link(),
        LinkState::Symlink { target: existing } => {
            let resolved = std::path::absolute(
                Path::new(&link)
                    .parent()
                    .unwrap_or_else(|| Path::new(""))
                    .join(&existing),
            )
            .unwrap_or_else(|_| PathBuf::from(&existing))
            .to_string_lossy()
            .into_owned();
            if resolved != target {
                remove_path(Path::new(&link)).map_err(|error| {
                    filesystem_error(input, "remove", &link, None, Some(entry_name), &error)
                })?;
                create_link()?;
            }
            Ok(())
        }
    }
}

fn ensure_shadow_auth_is_private(input: &ShadowInput<'_>) -> Result<(), CodexShadowHomeError> {
    let entry_name = "auth.json";
    let auth_path = join_path(&[input.effective_home_path, entry_name]);
    match read_link_state(input, entry_name, &auth_path)? {
        LinkState::Symlink { .. } => Err(CodexShadowHomeError::PrivateEntrySymlink(
            CodexShadowHomePrivateEntrySymlinkError {
                shared_home_path: input.shared_home_path.to_owned(),
                effective_home_path: input.effective_home_path.to_owned(),
                entry_name: entry_name.to_owned(),
                path: auth_path,
            },
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn temp_dir(prefix: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "{prefix}{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    #[test]
    fn uses_the_shared_home_for_continuation_and_the_shadow_home_for_runtime() {
        let root = temp_dir("ortres-codex-layout-");
        let shared_home = root.join("shared");
        let shadow_home = root.join("shadow-root").join("shadow");
        let layout = resolve_codex_home_layout(
            &CodexSettings {
                home_path: shared_home.to_string_lossy().into_owned(),
                shadow_home_path: shadow_home.to_string_lossy().into_owned(),
            },
            &root.to_string_lossy(),
        );
        let shared = shared_home.to_string_lossy().into_owned();
        let shadow = shadow_home.to_string_lossy().into_owned();
        assert_eq!(layout.mode, CodexHomeMode::AuthOverlay);
        assert_eq!(layout.shared_home_path, shared);
        assert_eq!(layout.effective_home_path.as_deref(), Some(shadow.as_str()));
        assert_eq!(layout.continuation_key, format!("codex:home:{shared}"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn direct_mode_defaults_to_the_home_codex_directory() {
        let home = temp_dir("ortres-codex-home-");
        let layout = resolve_codex_home_layout(
            &CodexSettings {
                home_path: String::new(),
                shadow_home_path: String::new(),
            },
            &home.to_string_lossy(),
        );
        assert_eq!(layout.mode, CodexHomeMode::Direct);
        assert!(layout.effective_home_path.is_none());
        assert!(layout.shared_home_path.ends_with(".codex"));
        let _ = fs::remove_dir_all(&home);
    }
}
