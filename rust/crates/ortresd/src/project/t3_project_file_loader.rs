#![allow(dead_code)]

//! Ported from `apps/server/src/project/T3ProjectFileLoader.ts`.

use std::fmt;
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;

use ortres_shared::t3_project_file::T3ProjectFileFromJson;
use serde_json::{Map, Value, json};

use crate::assets::media_file::open_regular_file;

const T3_PROJECT_FILE_NAME: &str = "t3.json";
// The repository chooses what this file is, so only a regular file of a sane size is read.
const MAX_T3_PROJECT_FILE_BYTES: u64 = 1024 * 1024;

fn read_project_file(file_path: &str) -> std::io::Result<String> {
    let mut raw = String::new();
    open_regular_file(file_path)?
        .take(MAX_T3_PROJECT_FILE_BYTES + 1)
        .read_to_string(&mut raw)?;
    if raw.len() as u64 > MAX_T3_PROJECT_FILE_BYTES {
        return Err(std::io::Error::other("file is too large"));
    }
    Ok(raw)
}

pub fn decode_t3_project_file_json(contents: &str) -> Result<Map<String, Value>, String> {
    T3ProjectFileFromJson::decode(contents).ok_or_else(|| "SchemaError".to_owned())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct T3ProjectFileLoadError {
    pub operation: String,
    pub workspace_root: String,
    pub file_path: String,
    pub cause: String,
}

impl T3ProjectFileLoadError {
    pub fn tag(&self) -> &'static str {
        "T3ProjectFileLoadError"
    }

    pub fn message(&self) -> String {
        format!(
            "Failed to {} {} at {}.",
            self.operation, T3_PROJECT_FILE_NAME, self.file_path
        )
    }
}

impl fmt::Display for T3ProjectFileLoadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for T3ProjectFileLoadError {}

pub struct T3ProjectFileLoader {
    warnings: Mutex<Vec<Value>>,
}

pub fn log_t3_project_file_load_error(error: &T3ProjectFileLoadError) -> Value {
    json!({
        "_tag": error.tag(),
        "operation": error.operation,
        "workspaceRoot": error.workspace_root,
        "filePath": error.file_path,
        "cause": error.cause,
        "message": error.message(),
        "errorTag": error.tag(),
    })
}

impl T3ProjectFileLoader {
    fn warn(&self, error: &T3ProjectFileLoadError) {
        if let Ok(mut warnings) = self.warnings.lock() {
            warnings.push(log_t3_project_file_load_error(error));
        }
    }

    pub async fn load(&self, workspace_root: &str) -> Option<Map<String, Value>> {
        let file_path = Path::new(workspace_root)
            .join(T3_PROJECT_FILE_NAME)
            .to_string_lossy()
            .into_owned();
        let path = file_path.clone();
        let read = tokio::task::spawn_blocking(move || read_project_file(&path)).await;
        let raw = match read.map_err(std::io::Error::other).and_then(|read| read) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(cause) => {
                let error = T3ProjectFileLoadError {
                    operation: "read".to_owned(),
                    workspace_root: workspace_root.to_owned(),
                    file_path,
                    cause: cause.to_string(),
                };
                self.warn(&error);
                return None;
            }
        };
        match decode_t3_project_file_json(&raw) {
            Ok(parsed) => Some(parsed),
            Err(cause) => {
                let error = T3ProjectFileLoadError {
                    operation: "decode".to_owned(),
                    workspace_root: workspace_root.to_owned(),
                    file_path,
                    cause,
                };
                self.warn(&error);
                None
            }
        }
    }
}

pub fn make() -> T3ProjectFileLoader {
    T3ProjectFileLoader {
        warnings: Mutex::new(Vec::new()),
    }
}

pub fn layer() -> T3ProjectFileLoader {
    make()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[cfg(unix)]
    #[tokio::test]
    async fn a_device_or_an_oversized_project_file_is_not_read() {
        let directory = tempdir().expect("tempdir");
        let workspace_root = directory.path().to_string_lossy().into_owned();
        let file = directory.path().join(T3_PROJECT_FILE_NAME);
        std::os::unix::fs::symlink("/dev/zero", &file).expect("symlink");
        let loader = layer();
        assert!(loader.load(&workspace_root).await.is_none());

        std::fs::remove_file(&file).expect("remove");
        let padding = " ".repeat(MAX_T3_PROJECT_FILE_BYTES as usize);
        std::fs::write(&file, format!("{{}}{padding}")).expect("write project file");
        assert!(loader.load(&workspace_root).await.is_none());
        let warnings = loader.warnings.lock().expect("warnings");
        assert_eq!(warnings.len(), 2);
        assert!(
            warnings
                .iter()
                .all(|warning| warning["operation"] == "read")
        );
    }

    #[tokio::test]
    async fn load_returns_none_for_malformed_json_without_failing() {
        let directory = tempdir().expect("tempdir");
        let workspace_root = directory.path().to_string_lossy().into_owned();
        std::fs::write(directory.path().join(T3_PROJECT_FILE_NAME), "{ not json")
            .expect("write project file");

        let loader = layer();
        let loaded = loader.load(&workspace_root).await;

        assert!(loaded.is_none());
        let Ok(warnings) = loader.warnings.lock() else {
            return;
        };
        assert_eq!(warnings.len(), 1);
        let first = &warnings[0];
        assert_eq!(first["_tag"], json!("T3ProjectFileLoadError"));
        assert_eq!(first["operation"], json!("decode"));
        assert_eq!(first["workspaceRoot"], json!(workspace_root));
        assert_eq!(
            first["filePath"],
            json!(
                directory
                    .path()
                    .join(T3_PROJECT_FILE_NAME)
                    .to_string_lossy()
                    .into_owned()
            )
        );
        assert_eq!(first["errorTag"], json!("T3ProjectFileLoadError"));
        assert_eq!(
            first["message"],
            json!(format!(
                "Failed to decode t3.json at {}.",
                directory
                    .path()
                    .join(T3_PROJECT_FILE_NAME)
                    .to_string_lossy()
            ))
        );
    }

    #[tokio::test]
    async fn load_returns_none_when_project_file_is_missing() {
        let directory = tempdir().expect("tempdir");
        let workspace_root = directory.path().to_string_lossy().into_owned();

        let loader = make();
        let loaded = loader.load(&workspace_root).await;

        assert!(loaded.is_none());
        let Ok(warnings) = loader.warnings.lock() else {
            return;
        };
        assert!(warnings.is_empty());
    }

    #[tokio::test]
    async fn load_decodes_valid_project_file() {
        let directory = tempdir().expect("tempdir");
        let workspace_root = directory.path().to_string_lossy().into_owned();
        std::fs::write(
            directory.path().join(T3_PROJECT_FILE_NAME),
            r#"{"scripts":[{"name":"test","command":"echo ok"}]}"#,
        )
        .expect("write project file");

        let loader = make();
        let loaded = loader.load(&workspace_root).await;

        assert!(loaded.is_some());
        let Ok(warnings) = loader.warnings.lock() else {
            return;
        };
        assert!(warnings.is_empty());
    }
}
