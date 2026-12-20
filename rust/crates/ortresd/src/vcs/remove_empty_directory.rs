#![allow(dead_code)]

//! Ported from `apps/server/src/vcs/removeEmptyDirectory.ts`.
//!
//! Removes `path` only while it is an empty directory. Succeeds with `false` when
//! anything else is there, including files written after the caller looked.
//! Other failures, such as a permission error, stay errors.

use std::fmt;
use std::io;

/// `RemoveEmptyDirectoryError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveEmptyDirectoryError {
    pub path: String,
    /// Maps `Schema.Defect()` as its display text.
    pub cause: String,
}

impl RemoveEmptyDirectoryError {
    pub fn tag(&self) -> &'static str {
        "RemoveEmptyDirectoryError"
    }

    pub fn message(&self) -> String {
        format!("Could not remove the directory {}.", self.path)
    }
}

impl fmt::Display for RemoveEmptyDirectoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for RemoveEmptyDirectoryError {}

/// `removeEmptyDirectory`.
pub fn remove_empty_directory(path: &str) -> Result<bool, RemoveEmptyDirectoryError> {
    match std::fs::remove_dir(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(false),
        Err(error) => Err(RemoveEmptyDirectoryError {
            path: path.to_owned(),
            cause: error.to_string(),
        }),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn removes_an_empty_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("empty");
        std::fs::create_dir(&target).expect("create dir");
        let path = target.to_string_lossy().into_owned();

        assert_eq!(remove_empty_directory(&path), Ok(true));
        assert!(!target.exists());
    }

    #[test]
    fn returns_false_when_the_directory_is_not_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("full");
        std::fs::create_dir(&target).expect("create dir");
        let kept = target.join("file.txt");
        std::fs::write(&kept, "data").expect("write file");
        let path = target.to_string_lossy().into_owned();

        assert_eq!(remove_empty_directory(&path), Ok(false));
        assert!(kept.exists());
    }

    #[test]
    fn reports_other_failures() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("missing").to_string_lossy().into_owned();

        let error = remove_empty_directory(&path).expect_err("missing directory fails");
        assert_eq!(error.tag(), "RemoveEmptyDirectoryError");
        assert_eq!(error.path, path);
        assert_eq!(
            error.message(),
            format!("Could not remove the directory {path}.")
        );
        assert_eq!(error.to_string(), error.message());
        assert!(!error.cause.is_empty());
    }
}
