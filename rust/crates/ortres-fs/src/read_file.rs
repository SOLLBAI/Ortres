//! `projects.readFile`, ported from `resolveReadTarget` and `readFile` in
//! `apps/server/src/workspace/WorkspaceFileSystem.ts`.
//!
//! Every error Node returns carries the platform's own failure text, so a path that would fail
//! is only [`ReadFile::Defer`], with the kind of failure: the caller hands the request to Node for
//! Node's own answer, or words the failure itself where there is no Node.

use std::fs::{self, File};
use std::io::{self, Read};

use sha2::{Digest, Sha256};

use ortres_paths::{expand_home_path, is_network_path};

use crate::collation::alone;
use crate::metadata::{
    MetadataHost, is_node_absolute, is_sep, is_server_internal_path, is_within_root,
    namespaced_path, strip_verbatim, to_host_drive_path,
};

/// `PROJECT_READ_FILE_MAX_BYTES` in WorkspaceFileSystem.ts.
pub const READ_FILE_MAX_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadFile {
    Read {
        relative_path: String,
        contents: String,
        byte_length: u64,
        truncated: bool,
        content_hash: String,
    },
    /// An optional file that is not there (`allowMissing`).
    Absent { relative_path: String },
    /// Node answers this one, with an error.
    Defer(ReadFailure),
}

/// `projectFileFailureContext` in ws.ts, without the paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadFailure {
    OutsideWorkspace,
    ResolvesOutsideWorkspace,
    NotAFile,
    Binary,
    WorkspaceUnreadable,
    Unreadable,
}

/// `cwd` must already be trimmed and non-empty, as `ProjectReadFileInput` leaves it.
pub fn read_file(
    cwd: &str,
    relative_path: &str,
    allow_missing: bool,
    host: &MetadataHost,
) -> ReadFile {
    let host_path = if relative_path.starts_with("~/") || relative_path.starts_with("~\\") {
        expand_home_path(relative_path, &host.home)
    } else {
        to_host_drive_path(relative_path)
    };
    // Touching a network path signs in to its host, so only the workspace's own share is read, and
    // by the resolved path that was compared.
    let host_path = if is_network_path(&host_path) {
        let resolved = resolve_absolute(&host_path);
        let is_inside = if alone() {
            is_within_root(&resolved, &resolve_absolute(cwd))
        } else {
            is_network_path(cwd)
        };
        if !is_inside {
            return ReadFile::Defer(ReadFailure::OutsideWorkspace);
        }
        // With a Node behind this server, the outcome is Node's to give.
        if !alone() {
            return ReadFile::Defer(ReadFailure::Unreadable);
        }
        resolved
    } else {
        host_path
    };
    let target = if is_node_absolute(&host_path) {
        match node_realpath(&host_path) {
            Ok(real) => Target::Exists {
                real,
                relative_path: relative_path.to_string(),
            },
            Err(error) if allow_missing && error.kind() == io::ErrorKind::NotFound => {
                Target::Absent(relative_path.to_string())
            }
            Err(_) => return ReadFile::Defer(ReadFailure::Unreadable),
        }
    } else {
        match resolve_in_root(cwd, relative_path, allow_missing) {
            Ok(target) => target,
            Err(failure) => return ReadFile::Defer(failure),
        }
    };
    match target {
        Target::Absent(relative_path) => ReadFile::Absent { relative_path },
        Target::Exists {
            real,
            relative_path,
        } => read_real_file(&real, relative_path, allow_missing, host),
    }
}

enum Target {
    Exists { real: String, relative_path: String },
    Absent(String),
}

/// `fs.promises.realpath`: Windows gets a resolved `\\?\` path, so a trailing dot is not trimmed.
pub fn node_realpath(path: &str) -> io::Result<String> {
    let real = fs::canonicalize(namespaced_path(path))?;
    Ok(strip_verbatim(&real.to_string_lossy()))
}

pub fn separator() -> char {
    if cfg!(windows) { '\\' } else { '/' }
}

/// `path.resolve` for an absolute path: normalized, no trailing separator but the root's.
pub fn resolve_absolute(path: &str) -> String {
    let mut resolved = if cfg!(windows) {
        ortres_paths::normalize_win32_path(path)
    } else {
        ortres_paths::normalize_posix_path(path)
    };
    let root = root_length(&resolved);
    while resolved.len() > root && resolved.ends_with(is_sep) {
        resolved.pop();
    }
    resolved
}

/// How much of a normalized absolute path `path.dirname` never takes away: `C:\`,
/// `\\server\share\` or `/`.
pub fn root_length(path: &str) -> usize {
    if !cfg!(windows) {
        return 1;
    }
    let Some(share) = path.strip_prefix(r"\\") else {
        return 3;
    };
    let end_of_share = share.match_indices('\\').nth(1);
    end_of_share.map_or(path.len(), |(index, _)| 2 + index + 1)
}

/// A root this port resolves exactly: `C:\...` on Windows, `/...` elsewhere. Without Node also a
/// share, such as a WSL distribution's.
pub fn is_plain_root(cwd: &str) -> bool {
    is_local_root(cwd) || (cfg!(windows) && alone() && is_share_root(cwd))
}

/// `\\server\share...`, but not the device paths `\\?\` and `\\.\`.
fn is_share_root(cwd: &str) -> bool {
    let mut parts = cwd.split(is_sep);
    let mut next = || parts.next().unwrap_or_default();
    let (first, second, server, share) = (next(), next(), next(), next());
    let is_name = |part: &str| !matches!(part, "" | "." | ".." | "?");
    first.is_empty() && second.is_empty() && is_name(server) && is_name(share)
}

/// `C:\...` on Windows, `/...` elsewhere: opening it signs in to no other machine.
pub fn is_local_root(cwd: &str) -> bool {
    if cfg!(windows) {
        let bytes = cwd.as_bytes();
        bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && is_sep(char::from(bytes[2]))
    } else {
        cwd.starts_with('/')
    }
}

/// `resolveRelativePathWithinRoot`, then the realpath walk of `resolveReadTarget`.
fn resolve_in_root(
    cwd: &str,
    relative_path: &str,
    allow_missing: bool,
) -> Result<Target, ReadFailure> {
    // A drive-relative path or an NTFS stream name resolves in ways not ported here.
    if !is_plain_root(cwd) || (cfg!(windows) && relative_path.contains(':')) {
        return Err(ReadFailure::Unreadable);
    }
    let root = resolve_absolute(cwd);
    let absolute = resolve_absolute(&format!("{root}{}{relative_path}", separator()));
    let prefix = if root.ends_with(is_sep) {
        root.clone()
    } else {
        format!("{root}{}", separator())
    };
    let fold = |text: &str| {
        if cfg!(windows) {
            text.to_lowercase()
        } else {
            text.to_string()
        }
    };
    if absolute.len() <= prefix.len() || !fold(&absolute).starts_with(&fold(&prefix)) {
        return Err(ReadFailure::OutsideWorkspace);
    }
    let inside = absolute
        .get(prefix.len()..)
        .ok_or(ReadFailure::OutsideWorkspace)?;
    let relative_to_root = if cfg!(windows) {
        inside.replace('\\', "/")
    } else {
        inside.to_string()
    };

    let real_root = match node_realpath(&root) {
        Ok(real) => real,
        // Storage cleanup removes idle worktrees but keeps their path.
        Err(error) if allow_missing && error.kind() == io::ErrorKind::NotFound => {
            return Ok(Target::Absent(relative_to_root));
        }
        Err(_) => return Err(ReadFailure::WorkspaceUnreadable),
    };
    let mut candidate = absolute.clone();
    loop {
        match node_realpath(&candidate) {
            Ok(real) => {
                let exists = candidate == absolute;
                // The missing tail below `real` is plain names, so `real` decides containment.
                if !is_within_root(&real, &real_root) {
                    return Err(ReadFailure::ResolvesOutsideWorkspace);
                }
                return Ok(if exists {
                    Target::Exists {
                        real,
                        relative_path: relative_to_root,
                    }
                } else {
                    Target::Absent(relative_to_root)
                });
            }
            Err(error) if allow_missing && error.kind() == io::ErrorKind::NotFound => {
                // An entry that exists but cannot resolve is a dangling link: Node fails.
                if fs::symlink_metadata(namespaced_path(&candidate)).is_ok() {
                    return Err(ReadFailure::Unreadable);
                }
                candidate = parent_of(&candidate)
                    .filter(|parent| *parent != candidate)
                    .ok_or(ReadFailure::Unreadable)?;
            }
            Err(_) => return Err(ReadFailure::Unreadable),
        }
    }
}

/// `path.dirname` of a resolved absolute path.
fn parent_of(path: &str) -> Option<String> {
    let index = path.rfind(is_sep)?;
    Some(path[..index.max(root_length(path)).min(path.len())].to_string())
}

fn read_real_file(
    real: &str,
    relative_path: String,
    allow_missing: bool,
    host: &MetadataHost,
) -> ReadFile {
    let fs_path = namespaced_path(real);
    let unreadable = ReadFile::Defer(ReadFailure::Unreadable);
    if is_server_internal_path(&fs_path, &host.server) {
        return ReadFile::Defer(ReadFailure::OutsideWorkspace);
    }
    // Checked before opening: a FIFO would block the open itself.
    match fs::metadata(&fs_path) {
        Ok(stat) if stat.is_file() => {}
        Err(error) if allow_missing && error.kind() == io::ErrorKind::NotFound => {
            return ReadFile::Absent { relative_path };
        }
        Ok(_) => return ReadFile::Defer(ReadFailure::NotAFile),
        Err(_) => return unreadable,
    }
    let Ok(file) = File::open(&fs_path) else {
        return unreadable;
    };
    let Ok(stat) = file.metadata() else {
        return unreadable;
    };
    if !stat.is_file() {
        return ReadFile::Defer(ReadFailure::NotAFile);
    }
    let size = stat.len();
    let mut bytes = Vec::new();
    if file
        .take(size.min(READ_FILE_MAX_BYTES))
        .read_to_end(&mut bytes)
        .is_err()
    {
        return unreadable;
    }
    let truncated = size > READ_FILE_MAX_BYTES;
    match decode_with_encoding(&bytes, truncated) {
        Some((contents, _encoding)) => ReadFile::Read {
            content_hash: content_hash(&contents),
            relative_path,
            contents,
            byte_length: size,
            truncated,
        },
        None => ReadFile::Defer(ReadFailure::Binary),
    }
}

/// SHA-256 of the decoded text, the same bytes an editor saves back.
pub fn content_hash(contents: &str) -> String {
    format!("{:x}", Sha256::digest(contents.as_bytes()))
}

/// Decode as UTF-8 first, then a BOM-marked UTF-16 or a common East Asian encoding. `None` is
/// Node's binary-file error.
pub fn decode(bytes: &[u8], truncated: bool) -> Option<String> {
    decode_with_encoding(bytes, truncated).map(|(text, _)| text)
}

pub fn decode_with_encoding(
    bytes: &[u8],
    truncated: bool,
) -> Option<(String, crate::legacy_encoding::LegacyEncoding)> {
    crate::legacy_encoding::decode(bytes, truncated)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn decodes_like_a_fatal_text_decoder() {
        assert_eq!(decode(b"\xEF\xBB\xBFhi", false).as_deref(), Some("hi"));
        assert_eq!(decode(b"a\0b", false), None);
        assert_eq!(decode(b"\xFF", false), None);
        // Not UTF-8, but a whole GBK pair.
        assert_eq!(decode(b"ab\xE2\x82", false).as_deref(), Some("ab\u{9227}"));
        assert_eq!(decode(b"ab\xE2\x82", true).as_deref(), Some("ab"));
        assert_eq!(decode(b"ab\xFF\xE2", true), None);
        assert_eq!(decode(b"\xFF\xA0\x80", false), None);
    }

    #[test]
    fn decodes_utf16_with_a_bom() {
        assert_eq!(decode(b"\xFF\xFEh\x00i\x00", false).as_deref(), Some("hi"));
        assert_eq!(decode(b"\xFE\xFF\x00h\x00i", false).as_deref(), Some("hi"));
        assert_eq!(decode(b"\xFF\xFEh\x00i", false), None);
        assert_eq!(decode(b"\xFF\xFEh\x00i", true).as_deref(), Some("h"));
        assert_eq!(
            decode(b"\xFF\xFE\x3D\xD8\x00\xDE", false).as_deref(),
            Some("😀")
        );
    }

    #[test]
    fn decodes_gbk_and_cp949_without_confusing_korean_for_chinese() {
        assert_eq!(
            decode(&[0xC4, 0xE3, 0xBA, 0xC3], false).as_deref(),
            Some("你好")
        );
        let cp949 = [
            0xB9, 0xE8, 0xC1, 0xA4, 0xB9, 0xF8, 0xC8, 0xA3, 0x2C, 0xB0, 0xC7, 0xC1, 0xB6, 0x20,
            0x31, 0xC1, 0xB8, 0x20, 0x4F, 0x50, 0x0A, 0x31, 0x30, 0x32, 0x34, 0x31, 0x30, 0x2C,
            0x37, 0x35, 0x2E, 0x36, 0x36, 0x34, 0x38, 0x0A,
        ];
        assert_eq!(
            decode(&cp949, false).as_deref(),
            Some("배정번호,건조 1존 OP\n102410,75.6648\n")
        );
        assert_eq!(decode(&cp949[0..8], false).as_deref(), Some("배정번호"));
    }

    #[test]
    fn keeps_real_binary_files_binary() {
        assert_eq!(decode(b"h\xC3(", false), None);
        assert_eq!(decode(&[0xFF, 0xFE, 0x68], true).as_deref(), Some(""));
        assert_eq!(decode(&[0xFF], false), None);
    }

    #[test]
    fn resolves_and_trims_like_path_resolve() {
        let (root, sep) = if cfg!(windows) {
            ("C:\\r", "\\")
        } else {
            ("/r", "/")
        };
        assert_eq!(
            resolve_absolute(&format!("{root}{sep}a{sep}..{sep}b{sep}")),
            format!("{root}{sep}b")
        );
        assert_eq!(
            resolve_absolute(if cfg!(windows) { "C:\\" } else { "/" }),
            if cfg!(windows) { "C:\\" } else { "/" }
        );
    }
}
