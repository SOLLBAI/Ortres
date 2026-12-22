#![allow(dead_code)]
//! Port of `apps/server/src/usage/usageTranscriptReader.ts`; reading records is in `read_chunks`.
//!
//! The directory walk, the stat pass and the guard hash are `crate::usage_transcript`'s.

pub mod read_chunks;

use std::path::Path;

use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};

use crate::agent_session_json::{JsonPath, JsonPathSegment};
use crate::usage_records::UsageRecord;

#[allow(unused_imports)]
pub use crate::usage_transcript::{
    GUARD_LENGTH, STREAMING_THRESHOLD_BYTES, TranscriptFile, TranscriptListing, fnv1a,
    list_transcript_files,
};

const READ_CHUNK_BYTES: usize = 256 * 1024;
const NEWLINE: u8 = 0x0a;
const CARRIAGE_RETURN: u8 = 0x0d;

/// Resume only if bytes before `resume_offset` match the guard hash; rewritten files would corrupt
/// totals.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptParsePosition {
    pub resume_offset: u64,
    pub guard_length: u64,
    pub guard_hash: u32,
    /// The format's encoded state, `null` for a format without one.
    pub state: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptParseResult {
    pub records: Vec<UsageRecord>,
    /// Unterminated tail records stay outside records/position so the next scan rereads them.
    pub tail_records: Vec<UsageRecord>,
    /// Timestamps, including tentative tail diagnostics; `position.state` only includes committed
    /// lines.
    pub malformed_records: Vec<i64>,
    pub position: TranscriptParsePosition,
    pub resumed: bool,
}

/// `SelectedFields`: each key is kept whole, or narrowed to its own fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectedFields {
    All,
    Fields(Vec<(&'static str, SelectedFields)>),
}

impl SelectedFields {
    /// Reads the TypeScript object literal's shape: `true`, or an object of the same.
    pub fn fields<const N: usize>(fields: [(&'static str, SelectedFields); N]) -> Self {
        Self::Fields(Vec::from(fields))
    }
}

fn select_usage_fields(fields: SelectedFields) -> Box<dyn Fn(&JsonPath) -> bool + Send> {
    Box::new(move |path| {
        let mut selected = &fields;
        for key in path {
            let SelectedFields::Fields(fields) = selected else {
                return true;
            };
            let JsonPathSegment::String(key) = key else {
                return false;
            };
            match fields.iter().find(|(name, _)| name == key) {
                Some((_, next)) => selected = next,
                None => return false,
            }
        }
        true
    })
}

pub async fn read_directory_volume_id(path: &str) -> String {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || crate::usage_service::node_volume_id(&path))
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

/// Set by the desktop app, from a value it persists, on its Windows server and
/// the WSL server it manages, so both can name one Windows directory alike
/// without merging separate machines that share a hostname and path.
pub const DESKTOP_HOST_SCOPE_ENV: &str = "ORTRES_DESKTOP_HOST_SCOPE";

/// Replaces each `\` and three octal digits with the character they name.
fn unescape_mount_field(field: &str) -> String {
    let mut result = String::with_capacity(field.len());
    let mut rest = field;
    while let Some(start) = rest.find('\\') {
        let (before, escape) = rest.split_at(start);
        result.push_str(before);
        let code = escape
            .get(1..4)
            .filter(|digits| digits.bytes().all(|digit| matches!(digit, b'0'..=b'7')))
            .and_then(|digits| u32::from_str_radix(digits, 8).ok())
            .and_then(char::from_u32);
        let length = match code {
            Some(character) => {
                result.push(character);
                4
            }
            None => {
                result.push('\\');
                1
            }
        };
        rest = escape.get(length..).unwrap_or("");
    }
    result.push_str(rest);
    result
}

fn normalize_windows_path(path: &str) -> String {
    let mut path = path.strip_suffix('\\').unwrap_or(path).to_owned();
    let bytes = path.as_bytes();
    if bytes.first().is_some_and(u8::is_ascii_lowercase)
        && bytes.get(1) == Some(&b':')
        && let Some(drive) = path.get_mut(..1)
    {
        drive.make_ascii_uppercase();
    }
    path
}

/// `WINDOWS_ROOT`: a drive or a UNC share, with at most one trailing backslash.
fn is_windows_root(path: &str) -> bool {
    let root = path.strip_suffix('\\').unwrap_or(path);
    if let [drive, b':'] = root.as_bytes() {
        return drive.is_ascii_alphabetic();
    }
    root.strip_prefix(r"\\")
        .and_then(|share| share.split_once('\\'))
        .is_some_and(|(host, share)| !host.is_empty() && !share.is_empty() && !share.contains('\\'))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowsMount {
    mount_point: String,
    windows_root: String,
}

/// The Windows directory behind the deepest mount holding `dir`, read from
/// `/proc/self/mountinfo` so a custom automount root resolves and an ext4
/// mount under `/mnt` never passes for a drive.
fn windows_mount_for(mount_info: &str, dir: &str) -> Option<WindowsMount> {
    let mut deepest: Option<(String, Option<String>)> = None;
    for line in mount_info.split('\n') {
        let fields: Vec<&str> = line.split(' ').collect();
        let field = |index: usize| fields.get(index).copied();
        let Some(separator) = (6..fields.len()).find(|index| field(*index) == Some("-")) else {
            continue;
        };
        let mount_point = unescape_mount_field(field(4).unwrap_or(""));
        let contains = mount_point == "/"
            || dir.strip_prefix(&mount_point).is_some_and(|rest| {
                rest.is_empty() || mount_point.ends_with('/') || rest.starts_with('/')
            });
        if !contains
            || deepest
                .as_ref()
                .is_some_and(|(deepest, _)| deepest.len() > mount_point.len())
        {
            continue;
        }
        // WSL2 mounts drives over 9p with `aname=drvfs;path=C:\`; WSL1 as `drvfs`.
        let options: Vec<&str> = field(separator + 3)
            .unwrap_or("")
            .split([',', ';'])
            .collect();
        let source = if options.contains(&"aname=drvfs") {
            options
                .iter()
                .find_map(|option| option.strip_prefix("path="))
                .map(str::to_owned)
        } else if field(separator + 1) == Some("drvfs") {
            Some(unescape_mount_field(field(separator + 2).unwrap_or("")))
        } else {
            None
        };
        let windows_root = source
            .filter(|source| is_windows_root(source))
            .map(|source| {
                std::iter::once(normalize_windows_path(&source))
                    .chain(
                        unescape_mount_field(field(3).unwrap_or("/"))
                            .split('/')
                            .filter(|part| !part.is_empty())
                            .map(str::to_owned),
                    )
                    .collect::<Vec<_>>()
                    .join("\\")
            });
        deepest = Some((mount_point, windows_root));
    }
    let (mount_point, windows_root) = deepest?;
    Some(WindowsMount {
        mount_point,
        windows_root: windows_root?,
    })
}

/// drvfs keeps the casing a path was typed with, while Windows reports the
/// on-disk names. Read those names rather than folding case, which would join
/// distinct entries of a case-sensitive directory.
async fn on_disk_names(mount_point: &str, parts: &[&str]) -> Option<Vec<String>> {
    let mut names = Vec::with_capacity(parts.len());
    let mut current = mount_point.to_owned();
    for part in parts {
        let mut directory = tokio::fs::read_dir(&current).await.ok()?;
        let mut entries = Vec::new();
        while let Some(entry) = directory.next_entry().await.ok()? {
            entries.push(entry.file_name().to_string_lossy().into_owned());
        }
        let name = if entries.iter().any(|entry| entry == part) {
            (*part).to_owned()
        } else {
            let folded = part.to_uppercase();
            let mut matches = entries
                .into_iter()
                .filter(|entry| entry.to_uppercase() == folded);
            let name = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            name
        };
        current = format!("{}/{name}", current.trim_end_matches('/'));
        names.push(name);
    }
    Some(names)
}

pub fn physical_source_id_of(scope: &str, windows_path: &str) -> String {
    let digest = Sha256::digest(format!("{scope}\0{windows_path}"));
    hex::encode(digest).chars().take(32).collect()
}

/// `realpath` as Windows reports it, without std's verbatim prefix.
async fn windows_real_path(dir: &str) -> Option<String> {
    let path = tokio::fs::canonicalize(dir).await.ok()?;
    let path = path.to_str()?;
    Some(match path.strip_prefix(r"\\?\UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => path.strip_prefix(r"\\?\").unwrap_or(path).to_owned(),
    })
}

/// Identifies a Windows directory the same way from the Windows server and from
/// a WSL server reading it through drvfs. Directories that are not Windows
/// backed, and servers the desktop app did not start, get none.
///
/// `platform` is Node's name for it, and `mount_info_path` is `/proc/self/mountinfo` outside tests.
pub async fn read_physical_source_id(
    dir: &str,
    scope: Option<&str>,
    platform: &str,
    mount_info_path: &Path,
) -> Option<String> {
    let scope = scope.filter(|scope| !scope.is_empty())?;
    if platform == "win32" {
        let path = windows_real_path(dir).await?;
        return Some(physical_source_id_of(scope, &normalize_windows_path(&path)));
    }
    if platform != "linux" {
        return None;
    }
    let mount_info = tokio::fs::read(mount_info_path).await.ok()?;
    let mount = windows_mount_for(&String::from_utf8_lossy(&mount_info), dir)?;
    let parts: Vec<&str> = dir
        .get(mount.mount_point.len()..)
        .unwrap_or("")
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let names = on_disk_names(&mount.mount_point, &parts).await?;
    let path = std::iter::once(mount.windows_root)
        .chain(names)
        .collect::<Vec<_>>()
        .join("\\");
    Some(physical_source_id_of(scope, &path))
}

/// Reads up to `length` bytes at `offset`, fewer when the file ends first.
async fn read_window(handle: &mut File, offset: u64, length: u64) -> std::io::Result<Vec<u8>> {
    handle.seek(SeekFrom::Start(offset)).await?;
    let mut window = Vec::new();
    handle.take(length).read_to_end(&mut window).await?;
    Ok(window)
}

async fn guard_matches(handle: &mut File, position: &TranscriptParsePosition) -> bool {
    if position.guard_length == 0 || position.guard_length > GUARD_LENGTH {
        return false;
    }
    let Some(start) = position.resume_offset.checked_sub(position.guard_length) else {
        return false;
    };
    read_window(handle, start, position.guard_length)
        .await
        .is_ok_and(|window| {
            window.len() as u64 == position.guard_length && fnv1a(&window) == position.guard_hash
        })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::fs;
    use std::path::PathBuf;

    #[test]
    fn discovers_nested_plain_and_zstd_files_within_the_requested_window() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("nested");
        fs::create_dir(&nested).unwrap();
        let plain = dir.path().join("active.jsonl");
        let compressed = nested.join("archived.jsonl.zst");
        let old = nested.join("old.jsonl.zst");
        for path in [
            &plain,
            &compressed,
            &old,
            &nested.join("unrelated.zst"),
            &nested.join("partial.jsonl.zst.tmp"),
        ] {
            fs::write(path, "content").unwrap();
        }
        fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
            .unwrap();
        let listed =
            list_transcript_files(dir.path().to_str().unwrap(), 1_767_225_600_000.0, None).unwrap();
        let mut files: Vec<PathBuf> = listed
            .files
            .iter()
            .map(|file| (&file.path).into())
            .collect();
        files.sort();
        let mut expected = vec![plain, compressed];
        expected.sort();
        assert_eq!(files, expected);
        assert_eq!(listed.walked.len(), 3);
        assert_eq!(listed.failed_paths, 0);
        assert!(listed.files.iter().all(|file| file.size > 0));
    }

    #[test]
    fn lists_files_in_directory_order() {
        fn in_order(folder: &Path, paths: &mut Vec<PathBuf>) {
            let mut entries: Vec<_> = fs::read_dir(folder)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            // Node's readdir sorts by bytes off Windows.
            if !cfg!(windows) {
                entries.sort();
            }
            for path in entries {
                if path.is_dir() {
                    in_order(&path, paths);
                } else {
                    paths.push(path);
                }
            }
        }
        let dir = tempfile::tempdir().unwrap();
        for index in 0..40 {
            let project = dir.path().join(format!("project-{index}"));
            fs::create_dir_all(project.join("sessions")).unwrap();
            fs::write(project.join("sessions").join("a.jsonl"), "").unwrap();
            fs::write(project.join("b.jsonl"), "").unwrap();
        }
        let listed = list_transcript_files(dir.path().to_str().unwrap(), 0.0, None).unwrap();
        let mut expected = Vec::new();
        in_order(dir.path(), &mut expected);
        let files: Vec<PathBuf> = listed
            .files
            .iter()
            .map(|file| (&file.path).into())
            .collect();
        assert_eq!(files.len(), 80);
        assert_eq!(files, expected);
    }

    const SCOPE: &str = "0123456789abcdef0123456789abcdef";

    /// One NTFS directory the Windows server reads natively and the WSL server through drvfs. The
    /// temp dir stands in for the drive's mount point.
    fn drvfs_fixture(dir: &Path, extra_mounts: impl Fn(&str) -> String) -> (String, PathBuf) {
        let drive = dir.join("drive c");
        fs::create_dir_all(
            drive
                .join("Users")
                .join("User")
                .join(".claude")
                .join("projects"),
        )
        .unwrap();
        let mount_point = drive.to_str().unwrap().replace('\\', "/");
        let escaped = mount_point.replace(' ', "\\040");
        let mount_info_path = dir.join("mountinfo");
        let lines = [
            "24 1 8:32 / / rw,relatime shared:1 - ext4 /dev/sdc rw,discard".to_owned(),
            format!(
                "81 24 0:61 / {escaped} rw,noatime shared:2 - 9p C:\\134 rw,dirsync,aname=drvfs;path=C:\\;uid=1000;gid=1000;symlinkroot=/mnt/,mmap,access=client,msize=65536,trans=fd"
            ),
            extra_mounts(&escaped),
        ];
        fs::write(&mount_info_path, lines.join("\n")).unwrap();
        (mount_point, mount_info_path)
    }

    #[tokio::test]
    async fn names_a_drvfs_directory_as_the_windows_server_names_it() {
        let dir = tempfile::tempdir().unwrap();
        let (mount_point, mount_info) = drvfs_fixture(dir.path(), |_| String::new());
        let id = read_physical_source_id(
            &format!("{mount_point}/users/user/.claude/projects"),
            Some(SCOPE),
            "linux",
            &mount_info,
        )
        .await;
        assert_eq!(
            id,
            Some(physical_source_id_of(
                SCOPE,
                r"C:\Users\User\.claude\projects"
            ))
        );
    }

    #[tokio::test]
    async fn gives_no_identity_to_native_or_shadowing_mounts_or_without_a_scope() {
        let dir = tempfile::tempdir().unwrap();
        let (mount_point, mount_info) = drvfs_fixture(dir.path(), |escaped| {
            format!("90 81 8:48 / {escaped}/Users rw,relatime - ext4 /dev/sdd rw")
        });
        let projects = format!("{mount_point}/Users/User/.claude/projects");
        let root = dir.path().to_str().unwrap().replace('\\', "/");
        for (path, scope, platform) in [
            (&projects, Some(SCOPE), "linux"),
            (&root, Some(SCOPE), "linux"),
            (&projects, None, "linux"),
            (&projects, Some(""), "linux"),
            (&projects, Some(SCOPE), "darwin"),
        ] {
            assert_eq!(
                read_physical_source_id(path, scope, platform, &mount_info).await,
                None
            );
        }
    }

    #[test]
    fn reads_wsl1_mounts_and_windows_roots() {
        let mount =
            |line: &str, dir: &str| windows_mount_for(line, dir).map(|mount| mount.windows_root);
        assert_eq!(
            mount(
                "5 1 0:4 /Users /mnt/u rw - drvfs d:\\134 rw",
                "/mnt/u/projects"
            ),
            Some(r"D:\Users".to_owned())
        );
        assert_eq!(mount("5 1 0:4 / /mnt/u rw - drvfs none rw", "/mnt/u"), None);
        assert_eq!(
            mount("5 1 0:4 / /mnt/u rw - drvfs D: rw", "/mnt/user"),
            None
        );
        for (path, expected) in [
            ("C:", true),
            ("C:\\", true),
            ("\\\\host\\share", true),
            ("\\\\host\\share\\", true),
            ("\\\\host", false),
            ("\\\\host\\share\\more", false),
            ("C:\\Users", false),
            ("C:\\\\", false),
        ] {
            assert_eq!(is_windows_root(path), expected, "{path}");
        }
        assert_eq!(unescape_mount_field(r"a\040b\134\9é\"), r"a b\\9é\");
        assert_eq!(normalize_windows_path("c:\\"), "C:");
    }

    #[test]
    fn selects_usage_fields_by_path() {
        use SelectedFields::All;
        let select = select_usage_fields(SelectedFields::fields([
            ("type", All),
            ("message", SelectedFields::fields([("usage", All)])),
        ]));
        let key = |key: &str| JsonPathSegment::String(key.to_owned());
        assert!(select(&vec![]));
        assert!(select(&vec![key("message")]));
        assert!(select(&vec![
            key("message"),
            key("usage"),
            JsonPathSegment::Number(0),
            JsonPathSegment::Null
        ]));
        assert!(!select(&vec![key("message"), key("content")]));
        assert!(!select(&vec![key("message"), JsonPathSegment::Number(0)]));
    }

    #[tokio::test]
    async fn a_missing_directory_has_no_volume_id() {
        let dir = tempfile::tempdir().unwrap();
        let id = read_directory_volume_id(dir.path().to_str().unwrap()).await;
        assert!(id.contains(':'), "{id}");
        let missing = dir.path().join("missing");
        assert_eq!(
            read_directory_volume_id(missing.to_str().unwrap()).await,
            ""
        );
    }
}
