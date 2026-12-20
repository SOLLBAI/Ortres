#![allow(dead_code)]
//! Port of apps/server/src/workspace/WorkspacePaths.ts 212 lines
//! Declarations: WorkspaceRootNotExistsError, WorkspaceRootCreateFailedError, WorkspaceRootStatFailedError, WorkspaceRootNotDirectoryError, WorkspacePathOutsideRootError, WorkspacePathsError, WorkspacePaths, make, layer

use std::path::Path;

#[derive(Debug, Clone)]
pub struct WorkspaceRootNotExistsError {
    pub workspace_root: String,
    pub normalized_workspace_root: String,
}

impl WorkspaceRootNotExistsError {
    pub fn new(workspace_root: &str, normalized_workspace_root: &str) -> Self {
        Self {
            workspace_root: workspace_root.to_string(),
            normalized_workspace_root: normalized_workspace_root.to_string(),
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Workspace root does not exist: {}",
            self.normalized_workspace_root
        )
    }
}

#[derive(Debug, Clone)]
pub struct WorkspaceRootCreateFailedError {
    pub workspace_root: String,
    pub normalized_workspace_root: String,
    pub cause: String,
}

impl WorkspaceRootCreateFailedError {
    pub fn new(workspace_root: &str, normalized_workspace_root: &str, cause: String) -> Self {
        Self {
            workspace_root: workspace_root.to_string(),
            normalized_workspace_root: normalized_workspace_root.to_string(),
            cause,
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Failed to create workspace root: {}",
            self.normalized_workspace_root
        )
    }
}

#[derive(Debug, Clone)]
pub struct WorkspaceRootStatFailedError {
    pub workspace_root: String,
    pub normalized_workspace_root: String,
    pub phase: String, // validate-existing | verify-created
    pub cause: String,
}

impl WorkspaceRootStatFailedError {
    pub fn new(
        workspace_root: &str,
        normalized_workspace_root: &str,
        phase: &str,
        cause: String,
    ) -> Self {
        Self {
            workspace_root: workspace_root.to_string(),
            normalized_workspace_root: normalized_workspace_root.to_string(),
            phase: phase.to_string(),
            cause,
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Failed to stat workspace root '{}' during '{}'.",
            self.normalized_workspace_root, self.phase
        )
    }
}

#[derive(Debug, Clone)]
pub struct WorkspaceRootNotDirectoryError {
    pub workspace_root: String,
    pub normalized_workspace_root: String,
}

impl WorkspaceRootNotDirectoryError {
    pub fn new(workspace_root: &str, normalized_workspace_root: &str) -> Self {
        Self {
            workspace_root: workspace_root.to_string(),
            normalized_workspace_root: normalized_workspace_root.to_string(),
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Workspace root is not a directory: {}",
            self.normalized_workspace_root
        )
    }
}

#[derive(Debug, Clone)]
pub struct WorkspacePathOutsideRootError {
    pub workspace_root: String,
    pub relative_path: String,
}

impl WorkspacePathOutsideRootError {
    pub fn new(workspace_root: &str, relative_path: &str) -> Self {
        Self {
            workspace_root: workspace_root.to_string(),
            relative_path: relative_path.to_string(),
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Workspace file path must be relative to the project root: {}",
            self.relative_path
        )
    }
}

#[derive(Debug, Clone)]
pub enum WorkspacePathsError {
    NotExists(WorkspaceRootNotExistsError),
    CreateFailed(WorkspaceRootCreateFailedError),
    StatFailed(WorkspaceRootStatFailedError),
    NotDirectory(WorkspaceRootNotDirectoryError),
    OutsideRoot(WorkspacePathOutsideRootError),
}

pub fn expand_home_path(path: &str, home: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        format!("{}/{}", home.trim_end_matches('/'), rest)
    } else if path == "~" {
        home.to_string()
    } else {
        path.to_string()
    }
}

pub fn normalize_workspace_root(
    workspace_root: &str,
    normalized_workspace_root: &str,
    create_if_missing: bool,
) -> Result<String, WorkspacePathsError> {
    // Simplified version of TS logic for Rust port
    // In TS, it does: normalized = path.resolve(expandHomePath(workspaceRoot.trim(), home))
    // Then stat, if not exists and createIfMissing, makeDirectory recursive, then stat again
    // For Rust, we take normalized_workspace_root as already resolved, and check existence

    let path = Path::new(normalized_workspace_root);

    let exists = path.exists();
    if !exists
        && create_if_missing
        && let Err(e) = std::fs::create_dir_all(path)
    {
        return Err(WorkspacePathsError::CreateFailed(
            WorkspaceRootCreateFailedError::new(
                workspace_root,
                normalized_workspace_root,
                e.to_string(),
            ),
        ));
    }

    let metadata = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => {
            if e.kind() == std::io::ErrorKind::NotFound {
                return Err(WorkspacePathsError::NotExists(
                    WorkspaceRootNotExistsError::new(workspace_root, normalized_workspace_root),
                ));
            } else {
                return Err(WorkspacePathsError::StatFailed(
                    WorkspaceRootStatFailedError::new(
                        workspace_root,
                        normalized_workspace_root,
                        if create_if_missing {
                            "verify-created"
                        } else {
                            "validate-existing"
                        },
                        e.to_string(),
                    ),
                ));
            }
        }
    };

    if !metadata.is_dir() {
        return Err(WorkspacePathsError::NotDirectory(
            WorkspaceRootNotDirectoryError::new(workspace_root, normalized_workspace_root),
        ));
    }

    Ok(normalized_workspace_root.to_string())
}

pub fn resolve_relative_path_within_root(
    workspace_root: &str,
    relative_path: &str,
) -> Result<(String, String), WorkspacePathsError> {
    let workspace_path = Path::new(workspace_root);
    let relative_path_obj = Path::new(relative_path);

    if relative_path_obj.is_absolute() {
        return Err(WorkspacePathsError::OutsideRoot(
            WorkspacePathOutsideRootError::new(workspace_root, relative_path),
        ));
    }

    let absolute_path = workspace_path.join(relative_path_obj);
    let absolute_path_normalized = match absolute_path.canonicalize() {
        Ok(p) => p,
        Err(_) => absolute_path, // If canonicalize fails (file doesn't exist), use joined path
    };

    // Only the host separator becomes `/`: on POSIX `\` is a file name character.
    // In Rust, we need to mimic path.relative and replaceAll path.sep with "/"
    // For simplicity, use relative path logic: strip workspace_root prefix
    let relative_to_root = match absolute_path_normalized.strip_prefix(workspace_path) {
        Ok(rel) => rel
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/"),
        Err(_) => {
            // Try canonicalize workspace_root too
            let ws_canonical = workspace_path
                .canonicalize()
                .unwrap_or_else(|_| workspace_path.to_path_buf());
            match absolute_path_normalized.strip_prefix(&ws_canonical) {
                Ok(rel) => rel
                    .to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/"),
                Err(_) => {
                    // If still fails, check if path is outside
                    // Use pathdiff or simple check
                    let abs_str = absolute_path_normalized.to_string_lossy().to_string();
                    let ws_str = workspace_path.to_string_lossy().to_string();
                    if !abs_str.starts_with(&ws_str) {
                        return Err(WorkspacePathsError::OutsideRoot(
                            WorkspacePathOutsideRootError::new(workspace_root, relative_path),
                        ));
                    }
                    // Fallback to relative_path as provided, normalized with / separator
                    relative_path.replace(std::path::MAIN_SEPARATOR, "/")
                }
            }
        }
    };

    if relative_to_root.is_empty()
        || relative_to_root == "."
        || relative_to_root.starts_with("../")
        || relative_to_root == ".."
        || Path::new(&relative_to_root).is_absolute()
    {
        return Err(WorkspacePathsError::OutsideRoot(
            WorkspacePathOutsideRootError::new(workspace_root, relative_path),
        ));
    }

    Ok((
        absolute_path_normalized.to_string_lossy().to_string(),
        relative_to_root,
    ))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn workspace_root_not_exists_error_message() {
        let err = WorkspaceRootNotExistsError::new("/ws", "/normalized/ws");
        assert_eq!(
            err.message(),
            "Workspace root does not exist: /normalized/ws"
        );
    }

    #[test]
    fn workspace_root_create_failed_error_message() {
        let err = WorkspaceRootCreateFailedError::new("/ws", "/normalized/ws", "cause".to_string());
        assert_eq!(
            err.message(),
            "Failed to create workspace root: /normalized/ws"
        );
    }

    #[test]
    fn workspace_root_stat_failed_error_message() {
        let err = WorkspaceRootStatFailedError::new(
            "/ws",
            "/normalized/ws",
            "validate-existing",
            "cause".to_string(),
        );
        assert_eq!(
            err.message(),
            "Failed to stat workspace root '/normalized/ws' during 'validate-existing'."
        );
    }

    #[test]
    fn workspace_root_not_directory_error_message() {
        let err = WorkspaceRootNotDirectoryError::new("/ws", "/normalized/ws");
        assert_eq!(
            err.message(),
            "Workspace root is not a directory: /normalized/ws"
        );
    }

    #[test]
    fn workspace_path_outside_root_error_message() {
        let err = WorkspacePathOutsideRootError::new("/ws", "../outside");
        assert_eq!(
            err.message(),
            "Workspace file path must be relative to the project root: ../outside"
        );
    }

    #[test]
    fn expand_home_path_cases() {
        assert_eq!(
            expand_home_path("~/custom", "/home/user"),
            "/home/user/custom"
        );
        assert_eq!(expand_home_path("~", "/home/user"), "/home/user");
        assert_eq!(expand_home_path("/absolute", "/home/user"), "/absolute");
        assert_eq!(expand_home_path("relative", "/home/user"), "relative");
    }

    #[test]
    fn resolve_relative_path_within_root_rejects_absolute() {
        let result = resolve_relative_path_within_root("/workspace", "/absolute/path");
        assert!(result.is_err());
        match result.unwrap_err() {
            WorkspacePathsError::OutsideRoot(_) => {}
            _ => panic!("expected OutsideRoot"),
        }
    }

    #[test]
    fn resolve_relative_path_within_root_rejects_dot_and_dotdot() {
        let result = resolve_relative_path_within_root("/workspace", ".");
        assert!(result.is_err());

        let result2 = resolve_relative_path_within_root("/workspace", "..");
        assert!(result2.is_err());

        let result3 = resolve_relative_path_within_root("/workspace", "../outside");
        assert!(result3.is_err());

        let result4 = resolve_relative_path_within_root("/workspace", "");
        assert!(result4.is_err());
    }

    #[test]
    fn resolve_relative_path_within_root_accepts_relative() {
        let result = resolve_relative_path_within_root("/workspace", "file.txt").unwrap();
        assert!(result.0.contains("file.txt"));
        assert_eq!(result.1, "file.txt");

        let result2 = resolve_relative_path_within_root("/workspace", "subdir/file.txt").unwrap();
        assert_eq!(result2.1, "subdir/file.txt");
    }

    #[test]
    fn resolve_relative_path_within_root_backslash_is_filename_on_posix() {
        // On POSIX `\` is a file name character, not separator
        // So "a\b" should be treated as single segment, not escape
        // This test documents the behavior comment: Only the host separator becomes `/`: on POSIX `\` is a file name character.
        let result = resolve_relative_path_within_root("/workspace", "a\\b");
        // On Windows, \ is separator, so it would be a/b, on POSIX it's a single file a\b
        // Our implementation replaces MAIN_SEPARATOR with /, so on Windows \ becomes /, on POSIX \ stays
        if std::path::MAIN_SEPARATOR == '\\' {
            // Windows: \ is separator, so relativeToRoot becomes a/b
            assert_eq!(result.unwrap().1, "a/b");
        } else {
            // POSIX: \ is filename char
            assert_eq!(result.unwrap().1, "a\\b");
        }
    }
}
