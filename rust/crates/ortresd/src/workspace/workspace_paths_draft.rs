// Light draft for X544+X545 - analysis only, not full port
// Shows error mapping and helpers planned

#[derive(Debug, thiserror::Error)]
pub enum WorkspacePathsDraftError {
    #[error("Workspace root does not exist: {normalized}")]
    NotExists { workspace_root: String, normalized: String },
    #[error("Failed to create workspace root: {normalized}")]
    CreateFailed { workspace_root: String, normalized: String, cause: String },
    #[error("Failed to stat workspace root '{normalized}' during '{phase}'.")]
    StatFailed { workspace_root: String, normalized: String, phase: String, cause: String },
    #[error("Workspace root is not a directory: {normalized}")]
    NotDirectory { workspace_root: String, normalized: String },
    #[error("Workspace file path must be relative to the project root: {relative}")]
    OutsideRoot { workspace_root: String, relative: String },
}

// draft fn signatures
pub fn normalize_workspace_root_draft(root: &str, home: &str) -> String {
    // expandHomePath trim + resolve would go here, needs ortres-paths
    format!("{}/{}", home, root.trim())
}

pub fn resolve_relative_within_root_draft(root: &str, rel: &str) -> Result<(String, String), WorkspacePathsDraftError> {
    if rel.is_empty() || rel == "." || rel == ".." || rel.starts_with("../") || rel.starts_with('/') {
        return Err(WorkspacePathsDraftError::OutsideRoot { workspace_root: root.to_string(), relative: rel.to_string() });
    }
    let abs = format!("{}/{}", root.trim_end_matches('/'), rel);
    Ok((abs, rel.to_string()))
}

// X545 draft GIT_BASH_DRIVE_PATTERN /^\/([a-zA-Z])(?:\/|$)/
pub const GIT_BASH_DRIVE_PATTERN_DRAFT: &str = r"^/([a-zA-Z])(?:/|$)";

pub fn to_host_drive_path_draft(platform: &str, path: &str) -> String {
    if platform == "win32" {
        // regex replace /c/x -> C:/  (draft, not regex exact)
        if path.len() >= 3 && path.starts_with('/') && path.chars().nth(1).map(|c| c.is_ascii_alphabetic()).unwrap_or(false) {
            let drive = path.chars().nth(1).unwrap().to_ascii_uppercase();
            return format!("{}:{}", drive, &path[2..]);
        }
        return path.to_string();
    }
    // linux path would spawn wslpath - draft ignores
    path.to_string()
}
