//! Turns the path a client named into the file it may read, or into nothing.
//!
//! Failures are kept in their `Schema.Defect` encoding: they end up as the `cause` of an
//! `AssetAccessError`, or in the log when a signed URL is opened.

use std::io::ErrorKind;
use std::sync::Arc;

use ortres_fs::metadata::{ServerDirs, is_server_internal_path, namespaced_path};
use serde_json::{Value, json};

use super::is_preview_dependency_path;
use crate::assets::media_file::RealPathError;
#[cfg(not(windows))]
use crate::assets::media_file::realpath_walk as host_real_path;
use crate::list_entries::node_fs_error;
use crate::workspace_paths::{
    path_is_absolute, path_join, path_relative, resolve_relative_path_within_root,
};

type PathCall<T, E> = Box<dyn Fn(&str) -> Result<T, E> + Send + Sync>;

/// The file lookups that decide what a URL may name, so that a test can swap a file between two.
pub struct AssetFileSystem {
    pub real_path: PathCall<String, RealPathError>,
    /// `stat(path).type === "File"`.
    pub is_file: PathCall<bool, std::io::Error>,
}

/// `FileSystem.realPath`, which is `fs.realpath.native` on Windows: it spells out letter case and 8.3
/// names, so `SSH~1` cannot stand for the hidden `.ssh`.
#[cfg(windows)]
fn host_real_path(path: &str) -> Result<String, RealPathError> {
    let resolved =
        std::fs::canonicalize(namespaced_path(&crate::workspace_paths::path_resolve(&[
            path,
        ])));
    let resolved = resolved.map_err(|cause| RealPathError {
        syscall: "realpath",
        path: path.to_owned(),
        cause,
    })?;
    Ok(ortres_fs::metadata::strip_verbatim(
        &resolved.to_string_lossy(),
    ))
}

impl AssetFileSystem {
    pub fn node() -> Self {
        Self {
            real_path: Box::new(host_real_path),
            is_file: Box::new(|path| Ok(std::fs::metadata(namespaced_path(path))?.is_file())),
        }
    }
}

fn is_link_loop(error: &std::io::Error) -> bool {
    let code = if cfg!(windows) {
        1921
    } else if cfg!(target_os = "linux") {
        40
    } else {
        62
    };
    error.raw_os_error() == Some(code)
}

/// What libuv answers `ENOENT` to.
fn is_missing(error: &std::io::Error) -> bool {
    // ERROR_INVALID_NAME, as for `a?.png`.
    error.kind() == ErrorKind::NotFound || (cfg!(windows) && error.raw_os_error() == Some(123))
}

/// A `PlatformError` of effect's `FileSystem`, as `Schema.Defect` encodes it.
pub(super) fn platform_error(
    method: &str,
    syscall: &str,
    path: &str,
    error: &std::io::Error,
) -> Value {
    platform_error_at(method, path, syscall, path, error)
}

fn real_path_error(path: &str, error: &RealPathError) -> Value {
    platform_error_at("realPath", path, error.syscall, &error.path, &error.cause)
}

/// `path` is what the caller asked for, `failing` what the failed lookup was on.
fn platform_error_at(
    method: &str,
    path: &str,
    syscall: &str,
    failing: &str,
    error: &std::io::Error,
) -> Value {
    if path.contains('\0') {
        let received = path.replace('\0', "\\x00");
        return json!({
            "name": "PlatformError",
            "message": format!(
                "FileSystem.{method}: The argument 'path' must be a string, Uint8Array, or URL \
                 without null bytes. Received '{received}'"
            ),
        });
    }
    let is_loop = is_link_loop(error);
    let tag = match error.kind() {
        ErrorKind::NotFound => "NotFound",
        ErrorKind::PermissionDenied => "PermissionDenied",
        ErrorKind::AlreadyExists => "AlreadyExists",
        ErrorKind::IsADirectory | ErrorKind::NotADirectory => "BadResource",
        ErrorKind::ResourceBusy => "Busy",
        _ if is_loop => "BadResource",
        _ => "Unknown",
    };
    let cause = if is_loop {
        json!({
            "name": "Error",
            "message": format!("ELOOP: too many symbolic links encountered, {syscall} '{failing}'"),
        })
    } else {
        node_fs_error(error, syscall, failing)
    };
    json!({
        "name": "PlatformError",
        "message": format!("{tag}: FileSystem.{method} ({path})"),
        "cause": cause,
    })
}

/// What the lookups below read from: the host's files, less the server's own.
pub struct AssetFiles {
    pub file_system: AssetFileSystem,
    pub server_dirs: ServerDirs,
}

#[derive(Debug, Clone)]
pub(super) struct WorkspaceFileRequest {
    pub workspace_root: String,
    pub relative_path: String,
    /// The HTML entry's folder, relative to the root, when serving one of its dependencies.
    pub preview_base_relative_path: Option<String>,
}

impl AssetFiles {
    fn real_path(&self, path: &str) -> Result<Option<String>, Value> {
        match (self.file_system.real_path)(path) {
            Ok(real_path) => Ok(Some(real_path)),
            Err(error) if is_missing(&error.cause) => Ok(None),
            Err(error) => Err(real_path_error(path, &error)),
        }
    }

    /// `canonical_file` itself when it is a file that the server does not keep for itself.
    fn servable_file(&self, canonical_file: String) -> Result<Option<String>, Value> {
        let is_file = match (self.file_system.is_file)(&canonical_file) {
            Ok(is_file) => is_file,
            Err(error) if is_missing(&error) => false,
            Err(error) => return Err(platform_error("stat", "stat", &canonical_file, &error)),
        };
        let is_servable = is_file
            && !is_server_internal_path(&namespaced_path(&canonical_file), &self.server_dirs);
        Ok(is_servable.then_some(canonical_file))
    }

    fn resolve_canonical_file(&self, file_path: &str) -> Result<Option<String>, Value> {
        match self.real_path(file_path)? {
            None => Ok(None),
            Some(canonical_file) => self.servable_file(canonical_file),
        }
    }

    fn resolve_canonical_workspace_file(
        &self,
        input: &WorkspaceFileRequest,
    ) -> Result<Option<String>, Value> {
        let Ok(resolved) =
            resolve_relative_path_within_root(&input.workspace_root, &input.relative_path)
        else {
            return Ok(None);
        };
        let canonical_root = self.real_path(&input.workspace_root)?;
        let canonical_file = self.real_path(&resolved.absolute_path)?;
        let (Some(canonical_root), Some(canonical_file)) = (canonical_root, canonical_file) else {
            return Ok(None);
        };

        let relative = path_relative(&canonical_root, &canonical_file);
        if relative.is_empty() || relative.starts_with("..") || path_is_absolute(&relative) {
            return Ok(None);
        }

        if let Some(preview_base) = &input.preview_base_relative_path {
            // The opened entry's own folder may be hidden; nothing below it, or reached outside
            // it, may.
            let canonical_base = self.real_path(&path_join(&canonical_root, preview_base))?;
            let below_base = canonical_base
                .map(|canonical_base| path_relative(&canonical_base, &canonical_file))
                .filter(|below| !below.starts_with("..") && !path_is_absolute(below));
            if !is_preview_dependency_path(below_base.as_deref().unwrap_or(&relative)) {
                return Ok(None);
            }
        }
        self.servable_file(canonical_file)
    }
}

async fn off_the_runtime<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Value> + Send + 'static,
) -> Result<T, Value> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(json!({ "name": "Error", "message": error.to_string() })))
}

pub(super) async fn real_path(files: &Arc<AssetFiles>, path: &str) -> Result<String, Value> {
    let (files, path) = (Arc::clone(files), path.to_owned());
    off_the_runtime(move || {
        (files.file_system.real_path)(&path).map_err(|error| real_path_error(&path, &error))
    })
    .await
}

pub(super) async fn resolve_canonical_file(
    files: &Arc<AssetFiles>,
    file_path: &str,
) -> Result<Option<String>, Value> {
    let (files, file_path) = (Arc::clone(files), file_path.to_owned());
    off_the_runtime(move || files.resolve_canonical_file(&file_path)).await
}

pub(super) async fn resolve_canonical_workspace_file(
    files: &Arc<AssetFiles>,
    input: WorkspaceFileRequest,
) -> Result<Option<String>, Value> {
    let files = Arc::clone(files);
    off_the_runtime(move || files.resolve_canonical_workspace_file(&input)).await
}

pub(super) async fn resolve_canonical_workspace_file_for_request(
    files: &Arc<AssetFiles>,
    input: WorkspaceFileRequest,
) -> Option<String> {
    let resolved = resolve_canonical_workspace_file(files, input.clone()).await;
    resolved.unwrap_or_else(|cause| {
        tracing::error!(
            workspace_root = %input.workspace_root,
            relative_path = %input.relative_path,
            %cause,
            "Failed to resolve canonical asset path."
        );
        None
    })
}
