#![allow(dead_code)]

//! Port of `apps/server/src/workspace/WorkspacePaths.ts`.
//!
//! `resolve_relative_path_within_root` is a security check, so it works on path text alone, with
//! Node's `path` rules: whether a file exists must not change the answer.

use std::fmt;
use std::io::ErrorKind;

pub use ortres_paths::expand_home_path;
use ortres_shared::js_text::js_trim;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRootNotExistsError {
    pub workspace_root: String,
    pub normalized_workspace_root: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRootCreateFailedError {
    pub workspace_root: String,
    pub normalized_workspace_root: String,
    pub cause: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceRootStatPhase {
    ValidateExisting,
    VerifyCreated,
}

impl WorkspaceRootStatPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ValidateExisting => "validate-existing",
            Self::VerifyCreated => "verify-created",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRootStatFailedError {
    pub workspace_root: String,
    pub normalized_workspace_root: String,
    pub phase: WorkspaceRootStatPhase,
    pub cause: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRootNotDirectoryError {
    pub workspace_root: String,
    pub normalized_workspace_root: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePathOutsideRootError {
    pub workspace_root: String,
    pub relative_path: String,
}

impl WorkspacePathOutsideRootError {
    pub fn message(&self) -> String {
        format!(
            "Workspace file path must be relative to the project root: {}",
            self.relative_path
        )
    }
}

impl fmt::Display for WorkspacePathOutsideRootError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for WorkspacePathOutsideRootError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspacePathsError {
    NotExists(WorkspaceRootNotExistsError),
    CreateFailed(WorkspaceRootCreateFailedError),
    StatFailed(WorkspaceRootStatFailedError),
    NotDirectory(WorkspaceRootNotDirectoryError),
    OutsideRoot(WorkspacePathOutsideRootError),
}

impl WorkspacePathsError {
    pub fn message(&self) -> String {
        match self {
            Self::NotExists(error) => format!(
                "Workspace root does not exist: {}",
                error.normalized_workspace_root
            ),
            Self::CreateFailed(error) => format!(
                "Failed to create workspace root: {}",
                error.normalized_workspace_root
            ),
            Self::StatFailed(error) => format!(
                "Failed to stat workspace root '{}' during '{}'.",
                error.normalized_workspace_root,
                error.phase.as_str()
            ),
            Self::NotDirectory(error) => format!(
                "Workspace root is not a directory: {}",
                error.normalized_workspace_root
            ),
            Self::OutsideRoot(error) => error.message(),
        }
    }
}

impl fmt::Display for WorkspacePathsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for WorkspacePathsError {}

// ---- Node's `path` module, for either platform ----

fn is_win32_separator(c: char) -> bool {
    c == '/' || c == '\\'
}

/// Drops empty and `.` segments and resolves `..`, which stops at the root.
fn normalize_tail<'a>(segments: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut kept = Vec::new();
    for segment in segments {
        match segment {
            "" | "." => {}
            ".." => {
                kept.pop();
            }
            _ => kept.push(segment),
        }
    }
    kept
}

/// The root `path.win32.resolve` reads off a path: its device, whether it is absolute, the rest.
fn split_win32_root(path: &str) -> (String, bool, &str) {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let rest = &path[2..];
        let absolute = rest.starts_with(is_win32_separator);
        return (path[..2].to_owned(), absolute, rest);
    }
    if !path.starts_with(is_win32_separator) {
        return (String::new(), false, path);
    }
    let unc = || {
        let (server, rest) = path[1..]
            .strip_prefix(is_win32_separator)?
            .split_once(is_win32_separator)?;
        if server.is_empty() {
            return None;
        }
        let share_on = rest.trim_start_matches(is_win32_separator);
        if share_on.is_empty() {
            return None;
        }
        if server == "." || server == "?" {
            return Some((format!("\\\\{server}"), true, &path[4..]));
        }
        let end = share_on.find(is_win32_separator).unwrap_or(share_on.len());
        Some((
            format!("\\\\{server}\\{}", &share_on[..end]),
            true,
            &share_on[end..],
        ))
    };
    unc().unwrap_or((String::new(), true, path))
}

/// `path.win32.resolve(...parts)`. `cwd` answers the current directory, or a drive's own.
fn win32_resolve(parts: &[&str], cwd: &dyn Fn(Option<&str>) -> String) -> String {
    let mut device = String::new();
    let mut absolute = false;
    let mut tails: Vec<String> = Vec::new();
    let mut take = |path: &str, device: &mut String| {
        let (part_device, part_absolute, rest) = split_win32_root(path);
        if !part_device.is_empty() {
            if device.is_empty() {
                *device = part_device;
            } else if device.to_lowercase() != part_device.to_lowercase() {
                // This part names another device, so it does not apply.
                return false;
            }
        }
        if !absolute {
            tails.push(rest.to_owned());
            absolute = part_absolute;
        }
        absolute && !device.is_empty()
    };
    let done = parts
        .iter()
        .rev()
        .filter(|part| !part.is_empty())
        .any(|part| take(part, &mut device));
    if !done {
        let base = if device.is_empty() {
            cwd(None)
        } else {
            let base = cwd(Some(&device));
            let (base_device, _, _) = split_win32_root(&base);
            if base_device.to_lowercase() == device.to_lowercase() {
                base
            } else {
                format!("{device}\\")
            }
        };
        take(&base, &mut device);
    }
    let tail = normalize_tail(
        tails
            .iter()
            .rev()
            .flat_map(|tail| tail.split(is_win32_separator)),
    );
    format!("{device}\\{}", tail.join("\\"))
}

/// `path.posix.resolve(...parts)`.
fn posix_resolve(parts: &[&str], cwd: &dyn Fn(Option<&str>) -> String) -> String {
    let start = parts.iter().rposition(|part| part.starts_with('/'));
    let base = if start.is_none() {
        cwd(None)
    } else {
        String::new()
    };
    let applied = &parts[start.unwrap_or(0)..];
    let tail = normalize_tail(
        base.split('/')
            .chain(applied.iter().flat_map(|part| part.split('/'))),
    );
    format!("/{}", tail.join("/"))
}

/// `path.relative` for two resolved paths.
fn relative_of_resolved<'a>(from: &'a str, to: &'a str, windows: bool) -> String {
    let separator = if windows { "\\" } else { "/" };
    let segments_of = |path: &'a str| -> Vec<&'a str> {
        path.split(separator)
            .filter(|segment| !segment.is_empty())
            .collect()
    };
    let (from_segments, to_segments) = (segments_of(from), segments_of(to));
    let common = from_segments
        .iter()
        .zip(&to_segments)
        .take_while(|(from, to)| {
            from == to || (windows && from.to_lowercase() == to.to_lowercase())
        })
        .count();
    // Nothing leads from one device to another.
    if windows && common == 0 && !from_segments.is_empty() {
        return to.to_owned();
    }
    let mut relative = vec![".."; from_segments.len() - common];
    relative.extend(&to_segments[common..]);
    relative.join(separator)
}

fn is_absolute_on(path: &str, windows: bool) -> bool {
    if windows {
        split_win32_root(path).1
    } else {
        path.starts_with('/')
    }
}

fn host_cwd(device: Option<&str>) -> String {
    // Windows keeps each drive's own directory in a variable named `=C:`.
    device
        .and_then(|device| std::env::var(format!("={device}")).ok())
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|cwd| cwd.to_string_lossy().into_owned())
        })
        .unwrap_or_default()
}

fn resolve_on(parts: &[&str], windows: bool, cwd: &dyn Fn(Option<&str>) -> String) -> String {
    if windows {
        win32_resolve(parts, cwd)
    } else {
        posix_resolve(parts, cwd)
    }
}

/// `path.isAbsolute` on this host.
pub(crate) fn path_is_absolute(path: &str) -> bool {
    is_absolute_on(path, cfg!(windows))
}

/// `path.resolve` on this host.
pub(crate) fn path_resolve(parts: &[&str]) -> String {
    resolve_on(parts, cfg!(windows), &host_cwd)
}

/// `path.relative` on this host.
pub(crate) fn path_relative(from: &str, to: &str) -> String {
    relative_of_resolved(&path_resolve(&[from]), &path_resolve(&[to]), cfg!(windows))
}

fn is_host_separator(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

/// `path.normalize` on this host.
pub(crate) fn path_normalize(path: &str) -> String {
    if cfg!(windows) {
        ortres_paths::normalize_win32_path(path)
    } else {
        ortres_paths::normalize_posix_path(path)
    }
}

/// `path.join(base, child)` on this host, for two parts that are not empty.
pub(crate) fn path_join(base: &str, child: &str) -> String {
    path_normalize(&format!("{base}/{child}"))
}

/// `path.basename` of a normalized path on this host.
pub(crate) fn path_basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches(is_host_separator);
    trimmed.rsplit(is_host_separator).next().unwrap_or(trimmed)
}

/// `path.dirname` of a normalized relative path on this host.
pub(crate) fn path_dirname(path: &str) -> &str {
    match path
        .trim_end_matches(is_host_separator)
        .rfind(is_host_separator)
    {
        None => ".",
        Some(0) => &path[..1],
        Some(index) => &path[..index],
    }
}

/// `path.extname` on this host.
pub(crate) fn path_extname(path: &str) -> &str {
    let base = path_basename(path);
    match base.rfind('.') {
        None | Some(0) => "",
        Some(_) if base == ".." => "",
        Some(index) => &base[index..],
    }
}

// ---- `WorkspacePaths` ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorkspacePath {
    pub absolute_path: String,
    pub relative_path: String,
}

fn stat_workspace_root(
    workspace_root: &str,
    normalized_workspace_root: &str,
    phase: WorkspaceRootStatPhase,
) -> Result<Option<std::fs::Metadata>, WorkspacePathsError> {
    match std::fs::metadata(normalized_workspace_root) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(cause) if cause.kind() == ErrorKind::NotFound => Ok(None),
        Err(cause) => Err(WorkspacePathsError::StatFailed(
            WorkspaceRootStatFailedError {
                workspace_root: workspace_root.to_owned(),
                normalized_workspace_root: normalized_workspace_root.to_owned(),
                phase,
                cause: cause.to_string(),
            },
        )),
    }
}

/// `normalizeWorkspaceRoot` after the path itself is resolved, for callers that hold both forms.
pub fn normalize_workspace_root(
    workspace_root: &str,
    normalized_workspace_root: &str,
    create_if_missing: bool,
) -> Result<String, WorkspacePathsError> {
    let mut stat = stat_workspace_root(
        workspace_root,
        normalized_workspace_root,
        WorkspaceRootStatPhase::ValidateExisting,
    )?;
    if stat.is_none() && create_if_missing {
        std::fs::create_dir_all(normalized_workspace_root).map_err(|cause| {
            WorkspacePathsError::CreateFailed(WorkspaceRootCreateFailedError {
                workspace_root: workspace_root.to_owned(),
                normalized_workspace_root: normalized_workspace_root.to_owned(),
                cause: cause.to_string(),
            })
        })?;
        stat = stat_workspace_root(
            workspace_root,
            normalized_workspace_root,
            WorkspaceRootStatPhase::VerifyCreated,
        )?;
    }
    match stat {
        None => Err(WorkspacePathsError::NotExists(
            WorkspaceRootNotExistsError {
                workspace_root: workspace_root.to_owned(),
                normalized_workspace_root: normalized_workspace_root.to_owned(),
            },
        )),
        Some(stat) if !stat.is_dir() => Err(WorkspacePathsError::NotDirectory(
            WorkspaceRootNotDirectoryError {
                workspace_root: workspace_root.to_owned(),
                normalized_workspace_root: normalized_workspace_root.to_owned(),
            },
        )),
        Some(_) => Ok(normalized_workspace_root.to_owned()),
    }
}

fn resolve_within_root_on(
    workspace_root: &str,
    relative_path: &str,
    windows: bool,
    cwd: &dyn Fn(Option<&str>) -> String,
) -> Result<ResolvedWorkspacePath, WorkspacePathOutsideRootError> {
    let outside = || WorkspacePathOutsideRootError {
        workspace_root: workspace_root.to_owned(),
        relative_path: relative_path.to_owned(),
    };
    if is_absolute_on(relative_path, windows) {
        return Err(outside());
    }
    let absolute_path = resolve_on(&[workspace_root, relative_path], windows, cwd);
    let relative = relative_of_resolved(
        &resolve_on(&[workspace_root], windows, cwd),
        &absolute_path,
        windows,
    );
    // Only the host separator becomes `/`: on POSIX `\` is a file name character.
    let relative_to_root = if windows {
        relative.replace('\\', "/")
    } else {
        relative
    };
    if relative_to_root.is_empty()
        || relative_to_root == "."
        || relative_to_root.starts_with("../")
        || relative_to_root == ".."
        || is_absolute_on(&relative_to_root, windows)
    {
        return Err(outside());
    }
    Ok(ResolvedWorkspacePath {
        absolute_path,
        relative_path: relative_to_root,
    })
}

/// `resolveRelativePathWithinRoot`.
pub fn resolve_relative_path_within_root(
    workspace_root: &str,
    relative_path: &str,
) -> Result<ResolvedWorkspacePath, WorkspacePathOutsideRootError> {
    resolve_within_root_on(workspace_root, relative_path, cfg!(windows), &host_cwd)
}

/// `WorkspacePaths`, with the home directory `~` stands for.
#[derive(Debug, Clone)]
pub struct WorkspacePaths {
    home: String,
}

/// `make`.
pub fn make(home: String) -> WorkspacePaths {
    WorkspacePaths { home }
}

/// `layer`: `make` for this host's user.
pub fn layer() -> WorkspacePaths {
    make(ortres_shared::host_process::home_directory())
}

impl WorkspacePaths {
    pub fn normalize_workspace_root(
        &self,
        workspace_root: &str,
        create_if_missing: bool,
    ) -> Result<String, WorkspacePathsError> {
        let expanded = expand_home_path(js_trim(workspace_root), &self.home);
        normalize_workspace_root(
            workspace_root,
            &path_resolve(&[&expanded]),
            create_if_missing,
        )
    }

    pub fn resolve_relative_path_within_root(
        &self,
        workspace_root: &str,
        relative_path: &str,
    ) -> Result<ResolvedWorkspacePath, WorkspacePathOutsideRootError> {
        resolve_relative_path_within_root(workspace_root, relative_path)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn text(path: &std::path::Path) -> String {
        path.to_str().unwrap().to_owned()
    }

    #[test]
    fn reads_names_off_paths_like_node() {
        for (path, base, extension) in [
            ("a/b.tar.gz", "b.tar.gz", ".gz"),
            ("a/.bashrc", ".bashrc", ""),
            ("a.d/file", "file", ""),
            ("a/file.", "file.", "."),
            ("..", "..", ""),
            ("a/b.html/", "b.html", ".html"),
        ] {
            assert_eq!(path_basename(path), base, "{path}");
            assert_eq!(path_extname(path), extension, "{path}");
        }
        assert_eq!(path_dirname("page.html"), ".");
        assert_eq!(path_dirname("a/b/page.html"), "a/b");
        assert_eq!(path_dirname("/page.html"), "/");
        let joined = path_join("a/b", "../c.css");
        assert_eq!(joined.replace('\\', "/"), "a/c.css");
        assert_eq!(path_join(".", "../c.css").replace('\\', "/"), "../c.css");
    }

    fn win32(root: &str, relative: &str) -> Option<(String, String)> {
        let cwd = |device: Option<&str>| match device {
            Some("D:" | "d:") => "D:\\own".to_owned(),
            _ => "C:\\cwd".to_owned(),
        };
        resolve_within_root_on(root, relative, true, &cwd)
            .ok()
            .map(|path| (path.absolute_path, path.relative_path))
    }

    fn posix(root: &str, relative: &str) -> Option<(String, String)> {
        resolve_within_root_on(root, relative, false, &|_| "/cwd".to_owned())
            .ok()
            .map(|path| (path.absolute_path, path.relative_path))
    }

    fn found(absolute: &str, relative: &str) -> Option<(String, String)> {
        Some((absolute.to_owned(), relative.to_owned()))
    }

    #[test]
    fn creates_missing_directories_when_create_if_missing_is_enabled() {
        let cwd = tempfile::tempdir().unwrap();
        let missing = text(&cwd.path().join("nested").join("new-project"));
        let resolved = layer().normalize_workspace_root(&missing, true).unwrap();
        assert_eq!(resolved, missing);
        assert!(std::fs::metadata(resolved).unwrap().is_dir());
    }

    #[test]
    fn rejects_paths_that_escape_the_workspace_root() {
        let cwd = tempfile::tempdir().unwrap();
        let error = layer()
            .resolve_relative_path_within_root(&text(cwd.path()), "../escape.md")
            .unwrap_err();
        assert_eq!(
            error.message(),
            "Workspace file path must be relative to the project root: ../escape.md"
        );
    }

    // On Windows `\` is a separator, so these names cannot exist there.
    #[cfg(not(windows))]
    #[test]
    fn keeps_a_backslash_in_a_name_as_part_of_the_name() {
        let cwd = tempfile::tempdir().unwrap();
        for relative_path in ["weird\\name.txt", "..\\..\\etc"] {
            assert_eq!(
                layer()
                    .resolve_relative_path_within_root(&text(cwd.path()), relative_path)
                    .unwrap(),
                ResolvedWorkspacePath {
                    absolute_path: text(&cwd.path().join(relative_path)),
                    relative_path: relative_path.to_owned(),
                }
            );
        }
    }

    #[test]
    fn answers_the_same_whether_or_not_the_path_exists() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("root");
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(parent.path().join("outside"), "").unwrap();
        std::fs::write(root.join("a").join("inside"), "").unwrap();
        let resolve = |path: &str| resolve_relative_path_within_root(&text(&root), path);
        for escape in [
            "a/../../outside",
            "a/../../missing",
            "missing/../../outside",
            "missing/../../missing",
            "a/..",
            "missing/..",
            "",
            ".",
            "./",
            "..",
        ] {
            assert!(resolve(escape).is_err(), "{escape}");
        }
        for (inside, relative) in [
            ("a/inside", "a/inside"),
            ("a/./missing", "a/missing"),
            ("missing/../a//inside", "a/inside"),
            ("..a/file", "..a/file"),
            ("~/file", "~/file"),
        ] {
            assert_eq!(resolve(inside).unwrap().relative_path, relative);
        }
        assert!(resolve(&text(&root.join("a"))).is_err());
    }

    #[test]
    fn posix_paths_stay_inside_the_root() {
        for escape in [
            "/etc/passwd",
            "/ws/a",
            "a/../..",
            "a/../../ws-other/file",
            "../ws",
            "..",
            ".",
            "",
            "a/../../../../etc",
        ] {
            assert_eq!(posix("/ws", escape), None, "{escape}");
        }
        assert_eq!(posix("/ws/", "a/../b/"), found("/ws/b", "b"));
        assert_eq!(posix("/ws", "C:\\x"), found("/ws/C:\\x", "C:\\x"));
        assert_eq!(
            posix("/ws", "..\\..\\etc"),
            found("/ws/..\\..\\etc", "..\\..\\etc")
        );
        assert_eq!(posix("/ws", "~/x"), found("/ws/~/x", "~/x"));
        assert_eq!(posix("/", "etc"), found("/etc", "etc"));
        assert_eq!(posix("ws", "a"), found("/cwd/ws/a", "a"));
        assert_eq!(posix("ws", "../a"), None);
    }

    #[test]
    fn windows_paths_stay_inside_the_root() {
        for escape in [
            "C:\\ws\\a",
            "c:/ws/a",
            "\\a",
            "/a",
            "\\\\server\\share\\a",
            "//server/share/a",
            "\\\\?\\C:\\ws\\a",
            "D:a",
            "D:..\\a",
            "C:..\\a",
            "C:",
            "..\\a",
            "a\\..\\..\\b",
            "a/..\\../b",
            "a/../../ws2/b",
            "..",
            ".",
            "",
        ] {
            assert_eq!(win32("C:\\ws", escape), None, "{escape}");
        }
        assert_eq!(win32("C:\\ws", "a/b\\..\\c"), found("C:\\ws\\a\\c", "a/c"));
        assert_eq!(win32("C:/ws/", "a\\"), found("C:\\ws\\a", "a"));
        assert_eq!(win32("C:\\ws", "../WS/a"), found("C:\\WS\\a", "a"));
        // A drive-relative path on the root's own drive starts from the root.
        assert_eq!(win32("C:\\ws", "c:a"), found("c:\\ws\\a", "a"));
        assert_eq!(win32("C:\\ws", "~\\a"), found("C:\\ws\\~\\a", "~/a"));
        assert_eq!(win32("C:\\", "a"), found("C:\\a", "a"));
        assert_eq!(win32("D:ws", "a"), found("D:\\own\\ws\\a", "a"));
        assert_eq!(win32("E:ws", "a"), found("E:\\ws\\a", "a"));
        assert_eq!(win32("\\ws", "a"), found("C:\\ws\\a", "a"));
        assert_eq!(
            win32("\\\\server\\share\\ws", "a"),
            found("\\\\server\\share\\ws\\a", "a")
        );
        assert_eq!(win32("\\\\server\\share\\ws", "..\\a"), None);
        assert_eq!(
            win32("\\\\server\\share", "..\\a"),
            found("\\\\server\\share\\a", "a")
        );
        assert_eq!(win32("\\\\?\\C:\\ws", "..\\..\\D:\\a"), None);
        assert_eq!(win32("\\\\?\\C:\\ws", "a"), found("\\\\?\\C:\\ws\\a", "a"));
    }

    #[test]
    fn expands_the_home_directory_and_trims_the_workspace_root() {
        let home = tempfile::tempdir().unwrap();
        let paths = make(text(home.path()));
        let project = text(&home.path().join("project"));
        assert_eq!(
            paths.normalize_workspace_root(" ~/project/ ", true),
            Ok(project)
        );
        assert_eq!(
            paths.normalize_workspace_root("~", false),
            Ok(text(home.path()))
        );
    }

    #[test]
    fn reports_missing_unusable_and_uncreatable_roots() {
        let cwd = tempfile::tempdir().unwrap();
        let missing = text(&cwd.path().join("missing"));
        let error = layer()
            .normalize_workspace_root(&missing, false)
            .unwrap_err();
        assert!(matches!(error, WorkspacePathsError::NotExists(_)));
        assert_eq!(
            error.message(),
            format!("Workspace root does not exist: {missing}")
        );

        let file = text(&cwd.path().join("file"));
        std::fs::write(&file, "").unwrap();
        let error = layer().normalize_workspace_root(&file, true).unwrap_err();
        assert!(matches!(error, WorkspacePathsError::NotDirectory(_)));
        assert_eq!(
            error.message(),
            format!("Workspace root is not a directory: {file}")
        );

        // Below a file, POSIX fails the stat and Windows the creation.
        let below = text(&cwd.path().join("file").join("below"));
        let error = layer().normalize_workspace_root(&below, true).unwrap_err();
        let expected = if cfg!(windows) {
            format!("Failed to create workspace root: {below}")
        } else {
            format!("Failed to stat workspace root '{below}' during 'validate-existing'.")
        };
        assert_eq!(error.message(), expected);
    }
}
