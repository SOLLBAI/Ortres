#![allow(dead_code)]

//! Antigravity profile path checks, ported from
//! `apps/server/src/provider/acp/AntigravityProfilePaths.ts`.

use std::fs::{canonicalize, symlink_metadata};
use std::path::{Path, PathBuf};

pub(crate) fn display_path(path: &Path) -> String {
    let text = path.to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{rest}");
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return rest.to_string();
        }
    }
    text
}

/// `antigravityManagedPath`.
pub async fn antigravity_managed_path(
    profile_root: &str,
    segments: &[String],
    kind: &str,
) -> Option<(String, std::fs::Metadata)> {
    let mut current = PathBuf::from(profile_root);
    let mut info = None;
    for (index, segment) in segments.iter().enumerate() {
        current = current.join(segment);
        let metadata = symlink_metadata(&current).ok()?;
        let expect_file = kind == "file" && index == segments.len() - 1;
        let wrong_type = if expect_file {
            !metadata.file_type().is_file()
        } else {
            !metadata.file_type().is_dir()
        };
        if metadata.file_type().is_symlink() || wrong_type {
            return None;
        }
        info = Some(metadata);
    }
    let info = info?;
    let current_text = display_path(&current);
    match canonicalize(&current) {
        Ok(real) if display_path(&real) == current_text => Some((current_text, info)),
        _ => None,
    }
}

/// `antigravityProfileRoot`.
pub async fn antigravity_profile_root(profile_directory: &str) -> Option<String> {
    canonicalize(profile_directory)
        .ok()
        .map(|path| display_path(&path))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::fs::{create_dir_all, write};

    use super::*;

    fn segments(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[tokio::test]
    async fn rejects_a_missing_component() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = antigravity_profile_root(&directory.path().to_string_lossy())
            .await
            .expect("root");
        assert!(
            antigravity_managed_path(&root, &segments(&["missing", "file"]), "file")
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn checks_the_expected_file_and_directory_types_at_each_component() {
        let directory = tempfile::tempdir().expect("tempdir");
        create_dir_all(directory.path().join("child")).expect("dir");
        write(directory.path().join("file"), "x").expect("file");
        let root = antigravity_profile_root(&directory.path().to_string_lossy())
            .await
            .expect("root");

        assert!(
            antigravity_managed_path(&root, &segments(&["file"]), "file")
                .await
                .is_some()
        );
        assert!(
            antigravity_managed_path(&root, &segments(&["child"]), "directory")
                .await
                .is_some()
        );
        assert!(
            antigravity_managed_path(&root, &segments(&["child"]), "file")
                .await
                .is_none()
        );
        assert!(
            antigravity_managed_path(&root, &segments(&["file"]), "directory")
                .await
                .is_none()
        );
        assert!(
            antigravity_managed_path(&root, &segments(&["file", "sub"]), "file")
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn returns_the_checked_path_and_metadata_for_a_file_below_the_profile() {
        let directory = tempfile::tempdir().expect("tempdir");
        create_dir_all(directory.path().join("bin")).expect("dir");
        write(directory.path().join("bin").join("cli.js"), "x").expect("file");
        let root = antigravity_profile_root(&directory.path().to_string_lossy())
            .await
            .expect("root");
        let (path, info) = antigravity_managed_path(&root, &segments(&["bin", "cli.js"]), "file")
            .await
            .expect("managed file");
        assert_eq!(
            path,
            display_path(&PathBuf::from(&root).join("bin").join("cli.js"))
        );
        assert!(info.is_file());
    }

    #[tokio::test]
    async fn returns_none_when_there_are_no_segments() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = antigravity_profile_root(&directory.path().to_string_lossy())
            .await
            .expect("root");
        assert!(
            antigravity_managed_path(&root, &[], "directory")
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn profile_root_resolves_a_real_directory_or_returns_none() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path_text = directory.path().to_string_lossy().to_string();
        let root = antigravity_profile_root(&path_text)
            .await
            .expect("real profile root");
        assert!(!root.is_empty());
        assert_eq!(
            antigravity_profile_root(&format!("{path_text}-missing")).await,
            None
        );
    }

    #[tokio::test]
    async fn rejects_a_symlinked_component() {
        let directory = tempfile::tempdir().expect("tempdir");
        let target = directory.path().join("target.txt");
        write(&target, "x").expect("target");
        let link = directory.path().join("link.txt");
        let created = create_file_symlink(&target, &link);
        if !created {
            return;
        }
        let root = antigravity_profile_root(&directory.path().to_string_lossy())
            .await
            .expect("root");
        assert!(
            antigravity_managed_path(&root, &segments(&["link.txt"]), "file")
                .await
                .is_none()
        );
    }

    #[cfg(unix)]
    fn create_file_symlink(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }

    #[cfg(windows)]
    fn create_file_symlink(target: &Path, link: &Path) -> bool {
        std::os::windows::fs::symlink_file(target, link).is_ok()
    }
}
