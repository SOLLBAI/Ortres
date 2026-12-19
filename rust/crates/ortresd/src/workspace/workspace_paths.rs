#![allow(dead_code)]
//! Ported from `apps/server/src/workspace/WorkspacePaths.ts`.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// `WorkspaceRootNotExistsError`: Workspace root does not exist error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRootNotExistsError {
    pub workspace_root: String,
    pub normalized_workspace_root: String,
}

impl WorkspaceRootNotExistsError {
    pub fn new(workspace_root: String, normalized_workspace_root: String) -> Self {
        Self {
            workspace_root,
            normalized_workspace_root,
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Workspace root does not exist: {}",
            self.normalized_workspace_root
        )
    }
}

/// `WorkspaceRootCreateFailedError`: Failed to create workspace root error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRootCreateFailedError {
    pub workspace_root: String,
    pub normalized_workspace_root: String,
    pub cause: String,
}

impl WorkspaceRootCreateFailedError {
    pub fn new(
        workspace_root: String,
        normalized_workspace_root: String,
        cause: String,
    ) -> Self {
        Self {
            workspace_root,
            normalized_workspace_root,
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

/// `WorkspaceRootStatFailedError`: Failed to stat workspace root error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRootStatFailedError {
    pub workspace_root: String,
    pub normalized_workspace_root: String,
    pub phase: StatPhase,
    pub cause: String,
}

/// `StatPhase`: The phase during which stat failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StatPhase {
    ValidateExisting,
    VerifyCreated,
}

impl std::fmt::Display for StatPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StatPhase::ValidateExisting => write!(f, "validate-existing"),
            StatPhase::VerifyCreated => write!(f, "verify-created"),
        }
    }
}

impl WorkspaceRootStatFailedError {
    pub fn new(
        workspace_root: String,
        normalized_workspace_root: String,
        phase: StatPhase,
        cause: String,
    ) -> Self {
        Self {
            workspace_root,
            normalized_workspace_root,
            phase,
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

/// `WorkspaceRootNotDirectoryError`: Workspace root is not a directory error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRootNotDirectoryError {
    pub workspace_root: String,
    pub normalized_workspace_root: String,
}

impl WorkspaceRootNotDirectoryError {
    pub fn new(workspace_root: String, normalized_workspace_root: String) -> Self {
        Self {
            workspace_root,
            normalized_workspace_root,
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Workspace root is not a directory: {}",
            self.normalized_workspace_root
        )
    }
}

/// `WorkspacePathOutsideRootError`: Workspace file path must be relative to the project root error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePathOutsideRootError {
    pub workspace_root: String,
    pub relative_path: String,
}

impl WorkspacePathOutsideRootError {
    pub fn new(workspace_root: String, relative_path: String) -> Self {
        Self {
            workspace_root,
            relative_path,
        }
    }

    pub fn message(&self) -> String {
        format!(
            "Workspace file path must be relative to the project root: {}",
            self.relative_path
        )
    }
}

/// `WorkspacePathsError`: Union type of all workspace path errors.
#[derive(Debug, Clone, PartialEq)]
pub enum WorkspacePathsError {
    RootNotExists(WorkspaceRootNotExistsError),
    RootCreateFailed(WorkspaceRootCreateFailedError),
    RootStatFailed(WorkspaceRootStatFailedError),
    RootNotDirectory(WorkspaceRootNotDirectoryError),
    PathOutsideRoot(WorkspacePathOutsideRootError),
}

impl WorkspacePathsError {
    pub fn message(&self) -> String {
        match self {
            WorkspacePathsError::RootNotExists(e) => e.message(),
            WorkspacePathsError::RootCreateFailed(e) => e.message(),
            WorkspacePathsError::RootStatFailed(e) => e.message(),
            WorkspacePathsError::RootNotDirectory(e) => e.message(),
            WorkspacePathsError::PathOutsideRoot(e) => e.message(),
        }
    }
}

/// `NormalizeWorkspaceRootOptions`: Options for normalizing workspace root.
#[derive(Debug, Clone, Default)]
pub struct NormalizeWorkspaceRootOptions {
    pub create_if_missing: bool,
}

/// `ResolveRelativePathInput`: Input for resolving relative path within root.
#[derive(Debug, Clone)]
pub struct ResolveRelativePathInput {
    pub workspace_root: String,
    pub relative_path: String,
}

/// `ResolveRelativePathResult`: Result of resolving relative path within root.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolveRelativePathResult {
    pub absolute_path: String,
    pub relative_path: String,
}

/// `WorkspacePaths`: Main service for workspace path operations.
pub struct WorkspacePaths;

impl WorkspacePaths {
    /// Create a new service instance.
    pub fn new() -> Self {
        Self
    }

    /// `normalizeWorkspaceRoot`: Normalize and validate workspace root path.
    pub fn normalize_workspace_root(
        &self,
        workspace_root: &str,
        options: Option<NormalizeWorkspaceRootOptions>,
    ) -> Result<String, WorkspacePathsError> {
        // Expand home path and resolve
        let expanded = expand_home_path(workspace_root.trim());
        let normalized = std::fs::canonicalize(&expanded)
            .unwrap_or_else(|_| PathBuf::from(&expanded))
            .to_string_lossy()
            .to_string();

        // Stat the workspace root
        let mut workspace_stat = self.stat_workspace_root(
            workspace_root,
            &normalized,
            StatPhase::ValidateExisting,
        )?;

        // Create if missing and options allow
        if workspace_stat.is_none() && options.map_or(false, |o| o.create_if_missing) {
            std::fs::create_dir_all(&normalized).map_err(|e| {
                WorkspacePathsError::RootCreateFailed(WorkspaceRootCreateFailedError::new(
                    workspace_root.to_string(),
                    normalized.clone(),
                    e.to_string(),
                ))
            })?;

            workspace_stat =
                self.stat_workspace_root(workspace_root, &normalized, StatPhase::VerifyCreated)?;
        }

        // Check if exists
        let stat = workspace_stat.ok_or_else(|| {
            WorkspacePathsError::RootNotExists(WorkspaceRootNotExistsError::new(
                workspace_root.to_string(),
                normalized.clone(),
            ))
        })?;

        // Check if directory
        if !stat.is_dir() {
            return Err(WorkspacePathsError::RootNotDirectory(
                WorkspaceRootNotDirectoryError::new(workspace_root.to_string(), normalized.clone()),
            ));
        }

        Ok(normalized)
    }

    /// `resolveRelativePathWithinRoot`: Resolve relative path within workspace root.
    pub fn resolve_relative_path_within_root(
        &self,
        input: ResolveRelativePathInput,
    ) -> Result<ResolveRelativePathResult, WorkspacePathsError> {
        // Check if absolute
        if Path::new(&input.relative_path).is_absolute() {
            return Err(WorkspacePathsError::PathOutsideRoot(
                WorkspacePathOutsideRootError::new(
                    input.workspace_root.clone(),
                    input.relative_path.clone(),
                ),
            ));
        }

        // Resolve absolute path
        let absolute_path = std::fs::canonicalize(&input.relative_path)
            .unwrap_or_else(|_| {
                Path::new(&input.workspace_root)
                    .join(&input.relative_path)
            })
            .to_string_lossy()
            .to_string();

        // Get relative path from root
        let relative_to_root = pathdiff::diff_paths(&absolute_path, &input.workspace_root)
            .unwrap_or_else(|| PathBuf::from(&absolute_path))
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");

        // Validate relative path
        if relative_to_root.is_empty()
            || relative_to_root == "."
            || relative_to_root.starts_with("../")
            || relative_to_root == ".."
            || Path::new(&relative_to_root).is_absolute()
        {
            return Err(WorkspacePathsError::PathOutsideRoot(
                WorkspacePathOutsideRootError::new(
                    input.workspace_root.clone(),
                    input.relative_path.clone(),
                ),
            ));
        }

        Ok(ResolveRelativePathResult {
            absolute_path,
            relative_path: relative_to_root,
        })
    }

    /// `statWorkspaceRoot`: Internal helper to stat workspace root.
    fn stat_workspace_root(
        &self,
        _workspace_root: &str,
        normalized_workspace_root: &str,
        _phase: StatPhase,
    ) -> Result<Option<std::fs::Metadata>, WorkspacePathsError> {
        match std::fs::metadata(normalized_workspace_root) {
            Ok(metadata) => Ok(Some(metadata)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(WorkspacePathsError::RootStatFailed(
                WorkspaceRootStatFailedError::new(
                    _workspace_root.to_string(),
                    normalized_workspace_root.to_string(),
                    _phase,
                    e.to_string(),
                ),
            )),
        }
    }
}

/// Helper to expand home path (simplified implementation).
fn expand_home_path(path: &str) -> String {
    if path.starts_with('~') {
        if let Some(home) = dirs::home_dir() {
            return path.replacen('~', &home.to_string_lossy(), 1);
        }
    }
    path.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_workspace_root_not_exists_error_message() {
        let error = WorkspaceRootNotExistsError::new(
            "/original".to_string(),
            "/normalized".to_string(),
        );
        assert_eq!(
            error.message(),
            "Workspace root does not exist: /normalized"
        );
    }

    #[test]
    fn test_workspace_root_create_failed_error_message() {
        let error = WorkspaceRootCreateFailedError::new(
            "/original".to_string(),
            "/normalized".to_string(),
            "permission denied".to_string(),
        );
        assert_eq!(
            error.message(),
            "Failed to create workspace root: /normalized"
        );
    }

    #[test]
    fn test_workspace_root_stat_failed_error_message() {
        let error = WorkspaceRootStatFailedError::new(
            "/original".to_string(),
            "/normalized".to_string(),
            StatPhase::ValidateExisting,
            "io error".to_string(),
        );
        assert_eq!(
            error.message(),
            "Failed to stat workspace root '/normalized' during 'validate-existing'."
        );
    }

    #[test]
    fn test_workspace_root_not_directory_error_message() {
        let error = WorkspaceRootNotDirectoryError::new(
            "/original".to_string(),
            "/normalized".to_string(),
        );
        assert_eq!(
            error.message(),
            "Workspace root is not a directory: /normalized"
        );
    }

    #[test]
    fn test_workspace_path_outside_root_error_message() {
        let error = WorkspacePathOutsideRootError::new(
            "/root".to_string(),
            "../outside".to_string(),
        );
        assert_eq!(
            error.message(),
            "Workspace file path must be relative to the project root: ../outside"
        );
    }

    #[test]
    fn test_stat_phase_display() {
        assert_eq!(StatPhase::ValidateExisting.to_string(), "validate-existing");
        assert_eq!(StatPhase::VerifyCreated.to_string(), "verify-created");
    }

    #[test]
    fn test_normalize_workspace_root_options_default() {
        let options = NormalizeWorkspaceRootOptions::default();
        assert!(!options.create_if_missing);
    }
}