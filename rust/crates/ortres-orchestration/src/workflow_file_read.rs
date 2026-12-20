#![allow(dead_code)]
//! Port of apps/server/src/orchestration-v2/workflowFileRead.ts 139 lines
//! Declarations: WorkflowFileIdentity, workflowFilesRoot, readContainedWorkflowFile

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowFileIdentity {
    pub dev: u64,
    pub ino: u64,
}

pub fn workflow_files_root(home: &str, config_dir: Option<&str>) -> PathBuf {
    let base = match config_dir.map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(home).join(".claude"),
    };
    base.join("projects")
}

#[derive(Debug, Clone)]
pub struct WorkflowFileReadInput {
    pub path: String,
    pub extension: String,
    pub byte_cap: usize,
    pub tail: bool,
    pub config_dir: Option<String>,
    pub from_offset: Option<WorkflowFileReadOffset>,
}

#[derive(Debug, Clone)]
pub struct WorkflowFileReadOffset {
    pub offset: u64,
    pub identity: Option<WorkflowFileIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowFileErrorReason {
    InvalidPath,
    RootUnavailable,
    NotFound,
    OutsideRoot,
    WrongExtension,
    NotRegularFile,
    ChangedDuringRead,
    ReadFailed,
}

#[derive(Debug)]
pub struct WorkflowFileError {
    pub reason: WorkflowFileErrorReason,
    pub path: String,
    pub cause: Option<String>,
}

impl std::fmt::Display for WorkflowFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?} for {}", self.reason, self.path)
    }
}

impl std::error::Error for WorkflowFileError {}

#[derive(Debug, Clone)]
pub struct WorkflowFileReadResult {
    pub path: String,
    pub contents: String,
    pub truncated: bool,
    pub start_offset: u64,
    pub end_offset: u64,
    pub identity: WorkflowFileIdentity,
}

fn is_absolute(path: &str) -> bool {
    Path::new(path).is_absolute()
}

fn extname(_path: &str) -> &str {
    // Unused helper kept for mapping TS extname concept, but node_extname is used for actual checks.
    ""
}

#[allow(clippy::collapsible_if)]
fn node_extname(path: &str) -> String {
    let file = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if let Some(dot) = file.rfind('.') {
        if dot != 0 {
            return file[dot..].to_string();
        }
    }
    String::new()
}

pub async fn read_contained_workflow_file(
    input: WorkflowFileReadInput,
    home: &str,
) -> Result<WorkflowFileReadResult, WorkflowFileError> {
    // invalid-path check
    if !is_absolute(&input.path) || node_extname(&input.path) != input.extension {
        return Err(WorkflowFileError {
            reason: WorkflowFileErrorReason::InvalidPath,
            path: input.path,
            cause: None,
        });
    }

    let root_raw = workflow_files_root(home, input.config_dir.as_deref());
    let root = tokio::fs::canonicalize(&root_raw)
        .await
        .map_err(|e| WorkflowFileError {
            reason: WorkflowFileErrorReason::RootUnavailable,
            path: input.path.clone(),
            cause: Some(e.to_string()),
        })?;

    let resolved = tokio::fs::canonicalize(&input.path)
        .await
        .map_err(|e| WorkflowFileError {
            reason: WorkflowFileErrorReason::NotFound,
            path: input.path.clone(),
            cause: Some(e.to_string()),
        })?;

    let root_str = root.to_string_lossy().to_string();
    let resolved_str = resolved.to_string_lossy().to_string();
    let sep = std::path::MAIN_SEPARATOR;
    if resolved != root && !resolved_str.starts_with(&format!("{root_str}{sep}")) {
        return Err(WorkflowFileError {
            reason: WorkflowFileErrorReason::OutsideRoot,
            path: resolved_str,
            cause: None,
        });
    }
    if node_extname(&resolved_str) != input.extension {
        return Err(WorkflowFileError {
            reason: WorkflowFileErrorReason::WrongExtension,
            path: resolved_str,
            cause: None,
        });
    }

    // open with O_RDONLY | O_NONBLOCK equivalent - tokio fs open
    let file = tokio::fs::File::open(&resolved)
        .await
        .map_err(|e| WorkflowFileError {
            reason: WorkflowFileErrorReason::ReadFailed,
            path: resolved_str.clone(),
            cause: Some(e.to_string()),
        })?;

    let metadata = file.metadata().await.map_err(|e| WorkflowFileError {
        reason: WorkflowFileErrorReason::ReadFailed,
        path: resolved_str.clone(),
        cause: Some(e.to_string()),
    })?;

    if !metadata.is_file() {
        return Err(WorkflowFileError {
            reason: WorkflowFileErrorReason::NotRegularFile,
            path: resolved_str,
            cause: None,
        });
    }

    // lstat check ino/dev - on Unix compare, on Windows skip
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let path_metadata =
            tokio::fs::symlink_metadata(&resolved)
                .await
                .map_err(|e| WorkflowFileError {
                    reason: WorkflowFileErrorReason::ReadFailed,
                    path: resolved_str.clone(),
                    cause: Some(e.to_string()),
                })?;
        if metadata.dev() != path_metadata.dev() || metadata.ino() != path_metadata.ino() {
            return Err(WorkflowFileError {
                reason: WorkflowFileErrorReason::ChangedDuringRead,
                path: resolved_str,
                cause: None,
            });
        }
        let identity = WorkflowFileIdentity {
            dev: metadata.dev(),
            ino: metadata.ino(),
        };
        #[allow(clippy::needless_return)] // the non-unix block below follows it
        return read_content(file, metadata.len(), input, identity, resolved_str).await;
    }

    #[cfg(not(unix))]
    {
        let identity = WorkflowFileIdentity { dev: 0, ino: 0 };
        read_content(file, metadata.len(), input, identity, resolved_str).await
    }
}

async fn read_content(
    mut file: tokio::fs::File,
    size: u64,
    input: WorkflowFileReadInput,
    identity: WorkflowFileIdentity,
    resolved_str: String,
) -> Result<WorkflowFileReadResult, WorkflowFileError> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    if let Some(from_offset) = input.from_offset {
        let start = if let Some(prev) = &from_offset.identity {
            if prev.dev == identity.dev && prev.ino == identity.ino && from_offset.offset <= size {
                from_offset.offset
            } else {
                0
            }
        } else {
            0
        };
        let cap = std::cmp::min(size.saturating_sub(start), input.byte_cap as u64) as usize;
        let mut buffer = vec![0u8; cap];
        file.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(|e| WorkflowFileError {
                reason: WorkflowFileErrorReason::ReadFailed,
                path: resolved_str.clone(),
                cause: Some(e.to_string()),
            })?;
        let bytes_read = file
            .read(&mut buffer)
            .await
            .map_err(|e| WorkflowFileError {
                reason: WorkflowFileErrorReason::ReadFailed,
                path: resolved_str.clone(),
                cause: Some(e.to_string()),
            })?;
        let read_slice = &buffer[..bytes_read];
        let line_end = read_slice
            .iter()
            .rposition(|&b| b == 0x0a)
            .map(|i| i + 1)
            .unwrap_or(0);
        let consumed = if line_end == 0 && bytes_read == input.byte_cap {
            bytes_read
        } else {
            line_end
        };
        let contents =
            String::from_utf8_lossy(&read_slice[..line_end.min(read_slice.len())]).to_string();
        let truncated = size.saturating_sub(start) > input.byte_cap as u64;
        return Ok(WorkflowFileReadResult {
            path: resolved_str,
            contents,
            truncated,
            start_offset: start,
            end_offset: start + consumed as u64,
            identity,
        });
    }

    let buf_len = std::cmp::min(
        size,
        (input.byte_cap + if input.tail { 1 } else { 0 }) as u64,
    ) as usize;
    let truncated = size > buf_len as u64;
    let offset = if input.tail {
        size.saturating_sub(buf_len as u64)
    } else {
        0
    };
    let mut buffer = vec![0u8; buf_len];
    file.seek(std::io::SeekFrom::Start(offset))
        .await
        .map_err(|e| WorkflowFileError {
            reason: WorkflowFileErrorReason::ReadFailed,
            path: resolved_str.clone(),
            cause: Some(e.to_string()),
        })?;
    let bytes_read = file
        .read(&mut buffer)
        .await
        .map_err(|e| WorkflowFileError {
            reason: WorkflowFileErrorReason::ReadFailed,
            path: resolved_str.clone(),
            cause: Some(e.to_string()),
        })?;

    Ok(WorkflowFileReadResult {
        path: resolved_str,
        contents: String::from_utf8_lossy(&buffer[..bytes_read]).to_string(),
        truncated,
        start_offset: offset,
        end_offset: offset + bytes_read as u64,
        identity,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn workflow_files_root_uses_home_dot_claude_when_config_dir_empty() {
        let root = workflow_files_root("/home/user", None);
        assert!(root.to_string_lossy().contains(".claude"));
        assert!(root.to_string_lossy().ends_with("projects"));
    }

    #[test]
    fn workflow_files_root_trims_config_dir() {
        let root = workflow_files_root("/home/user", Some("  /custom/config  "));
        assert_eq!(root, PathBuf::from("/custom/config").join("projects"));
    }

    #[test]
    fn node_extname_matches_ts_behavior() {
        assert_eq!(node_extname("/path/file.json"), ".json");
        assert_eq!(node_extname("/path/file"), "");
        assert_eq!(node_extname("/path/.hidden"), "");
    }

    #[test]
    fn is_absolute_checks() {
        // On Windows, /tmp/file is not absolute (needs drive or \\), so test with platform specific
        #[cfg(unix)]
        {
            assert!(is_absolute("/tmp/file"));
        }
        #[cfg(windows)]
        {
            assert!(is_absolute("C:\\tmp\\file"));
            assert!(is_absolute("C:/tmp/file"));
        }
        assert!(!is_absolute("relative/path"));
    }

    #[tokio::test]
    async fn invalid_path_rejects_relative() {
        let input = WorkflowFileReadInput {
            path: "relative/path.json".to_string(),
            extension: ".json".to_string(),
            byte_cap: 100,
            tail: false,
            config_dir: None,
            from_offset: None,
        };
        let err = read_contained_workflow_file(input, "/tmp")
            .await
            .unwrap_err();
        assert_eq!(err.reason, WorkflowFileErrorReason::InvalidPath);
    }

    #[tokio::test]
    async fn wrong_extension_rejected() {
        let input = WorkflowFileReadInput {
            path: "/tmp/file.txt".to_string(),
            extension: ".json".to_string(),
            byte_cap: 100,
            tail: false,
            config_dir: None,
            from_offset: None,
        };
        let err = read_contained_workflow_file(input, "/tmp")
            .await
            .unwrap_err();
        assert_eq!(err.reason, WorkflowFileErrorReason::InvalidPath);
    }
}
