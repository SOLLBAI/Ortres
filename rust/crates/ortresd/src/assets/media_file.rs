#![allow(dead_code)]
use std::collections::HashSet;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use ortres_fs::metadata::{namespaced_path, strip_verbatim};

use crate::workspace_paths::path_resolve;

#[derive(Debug)]
pub struct MediaFileOpenError {
    pub path: String,
    pub cause: std::io::Error,
}

impl std::fmt::Display for MediaFileOpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Failed to open media file '{}'.", self.path)
    }
}
impl std::error::Error for MediaFileOpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

#[derive(Debug)]
pub struct MediaFileReadError {
    pub path: String,
    pub cause: std::io::Error,
}

impl std::fmt::Display for MediaFileReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Failed to read media file '{}'.", self.path)
    }
}
impl std::error::Error for MediaFileReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

#[derive(Debug)]
pub struct MediaFileStatError {
    pub path: String,
    pub cause: std::io::Error,
}
impl std::fmt::Display for MediaFileStatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Failed to read metadata for media file '{}'.", self.path)
    }
}
impl std::error::Error for MediaFileStatError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

#[derive(Debug)]
pub struct FileIdentity {
    pub device: String,
    pub inode: String,
}

#[derive(Debug, Clone)]
pub struct BigIntStats {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime_ns: u128,
    pub ctime_ns: u128,
    pub is_file: bool,
}

#[derive(Debug)]
pub struct OpenMediaFile {
    pub file: tokio::fs::File,
    pub info: BigIntStats,
    pub path: PathBuf,
}

#[cfg(unix)]
fn meta_dev_ino(meta: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

#[cfg(not(unix))]
fn meta_dev_ino(_meta: &std::fs::Metadata) -> (u64, u64) {
    (0, 0)
}

#[cfg(unix)]
fn meta_times(meta: &std::fs::Metadata) -> (u128, u128) {
    use std::os::unix::fs::MetadataExt;
    fn to_nanos(seconds: i64, nanos: i64) -> u128 {
        let total = i128::from(seconds) * 1_000_000_000 + i128::from(nanos);
        if total < 0 { 0 } else { total as u128 }
    }
    (
        to_nanos(meta.mtime(), meta.mtime_nsec()),
        to_nanos(meta.ctime(), meta.ctime_nsec()),
    )
}

#[cfg(not(unix))]
fn meta_times(meta: &std::fs::Metadata) -> (u128, u128) {
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let ctime = meta
        .created()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(mtime);
    (mtime, ctime)
}

fn make_bigint_stats(meta: &std::fs::Metadata, is_file: bool) -> BigIntStats {
    let (dev, ino) = meta_dev_ino(meta);
    let (mtime_ns, ctime_ns) = meta_times(meta);
    BigIntStats {
        dev,
        ino,
        size: meta.len(),
        mtime_ns,
        ctime_ns,
        is_file,
    }
}

/// Which lookup of a real path failed, and on what: Node's error names both.
#[derive(Debug)]
pub(crate) struct RealPathError {
    pub syscall: &'static str,
    pub path: String,
    pub cause: std::io::Error,
}

impl From<RealPathError> for std::io::Error {
    fn from(error: RealPathError) -> Self {
        error.cause
    }
}

/// What a link holds, as libuv reads it. `None` for a volume mounted in a folder
/// (`\\?\Volume{…}\`), which libuv takes for the folder.
fn link_target(target: &str, windows: bool) -> Option<String> {
    if !windows {
        return Some(target.to_owned());
    }
    let path = strip_verbatim(target);
    let is_volume =
        path != target && !path.starts_with(r"\\") && path.as_bytes().get(1) != Some(&b':');
    (!is_volume).then_some(path)
}

/// `realpathLikeFileSystem`: `fs.realpath`, whose walk keeps the letter case and the 8.3 names it was
/// given, unlike `canonicalize`.
pub(crate) fn realpath_walk(file_path: &str) -> Result<String, RealPathError> {
    fn attempt<T>(
        syscall: &'static str,
        path: &str,
        call: impl FnOnce(PathBuf) -> std::io::Result<T>,
    ) -> Result<T, RealPathError> {
        call(namespaced_path(path)).map_err(|cause| RealPathError {
            syscall,
            path: path.to_owned(),
            cause,
        })
    }
    let mut path = path_resolve(&[file_path]);
    let mut position = root_length(&path, cfg!(windows));
    let mut known_hard = HashSet::new();
    if cfg!(windows) {
        attempt("lstat", &path[..position], std::fs::symlink_metadata)?;
    }
    while position < path.len() {
        let previous = path[..position].to_owned();
        let part = path[position..].find(std::path::is_separator);
        let end = part.map_or(path.len(), |length| position + length);
        let base = path[..end].to_owned();
        position = part.map_or(end, |_| end + 1);
        if known_hard.contains(&base) {
            continue;
        }
        if !attempt("lstat", &base, std::fs::symlink_metadata)?.is_symlink() {
            known_hard.insert(base);
            continue;
        }
        // Fails on a link to nothing and on a loop, which would never end here.
        attempt("stat", &base, std::fs::metadata)?;
        let target = attempt("readlink", &base, std::fs::read_link)?;
        let Some(target) = link_target(&target.to_string_lossy(), cfg!(windows)) else {
            known_hard.insert(base);
            continue;
        };
        path = path_resolve(&[&previous, &target, &path[position..]]);
        position = root_length(&path, cfg!(windows));
        if cfg!(windows) {
            attempt("lstat", &path[..position], std::fs::symlink_metadata)?;
        }
    }
    Ok(path)
}

/// The length of what Node's `splitRoot` takes off a resolved path.
fn root_length(path: &str, windows: bool) -> usize {
    let is_separator = |c: char| c == '/' || (windows && c == '\\');
    let bytes = path.as_bytes();
    let device = if !windows {
        0
    } else if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        2
    } else if let Some(rest) = path.strip_prefix(r"\\") {
        let mut parts = rest.split(is_separator);
        match (parts.next(), parts.next()) {
            (Some(server), Some(share)) if !server.is_empty() && !share.is_empty() => {
                2 + server.len() + 1 + share.len()
            }
            _ => 0,
        }
    } else {
        0
    };
    path.len() - path[device..].trim_start_matches(is_separator).len()
}

fn is_safe_integer(n: i64) -> bool {
    // JS safe integer: -(2^53-1) .. 2^53-1
    const MAX_SAFE: i64 = 9_007_199_254_740_991;
    (-MAX_SAFE..=MAX_SAFE).contains(&n)
}

pub async fn open_media_file(
    file_path: &str,
    identity: Option<FileIdentity>,
) -> Result<Option<OpenMediaFile>, MediaFileOpenError> {
    let path = file_path.to_owned();
    let opened = tokio::task::spawn_blocking(move || open_canonical_file(&path, identity.as_ref()))
        .await
        .unwrap_or_else(|cause| Err(std::io::Error::other(cause)));
    match opened {
        Ok(opened) => Ok(opened.map(|(file, info)| OpenMediaFile {
            file: tokio::fs::File::from_std(file),
            info,
            path: PathBuf::from(file_path),
        })),
        Err(cause) => Err(MediaFileOpenError {
            path: file_path.to_owned(),
            cause,
        }),
    }
}

fn open_canonical_file(
    file_path: &str,
    identity: Option<&FileIdentity>,
) -> std::io::Result<Option<(std::fs::File, BigIntStats)>> {
    let is_expected = |stats: &BigIntStats| {
        identity.is_none_or(|expected| {
            stats.dev.to_string() == expected.device && stats.ino.to_string() == expected.inode
        })
    };
    let same_file = |one: &BigIntStats, other: &BigIntStats| {
        other.is_file && one.dev == other.dev && one.ino == other.ino
    };
    let before = lstat(file_path)?;
    if !before.is_file || before.ino == 0 || !is_expected(&before) {
        return Ok(None);
    }
    let file = open_without_following(file_path)?;
    let info = file_stats(&file)?;
    if !same_file(&before, &info) || !is_expected(&info) {
        return Ok(None);
    }
    // Match FileSystem.realPath's JS behavior; native realpath expands Windows 8.3 names too.
    if realpath_walk(file_path)? != file_path {
        return Ok(None);
    }
    let after = lstat(file_path)?;
    Ok(same_file(&info, &after).then_some((file, info)))
}

#[cfg(unix)]
fn open_without_following(file_path: &str) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    // O_NOFOLLOW | O_NONBLOCK, whose values differ by system and, on Linux, by architecture.
    let flags = if cfg!(not(target_os = "linux")) {
        0x0100 | 0x0004
    } else if cfg!(any(target_arch = "aarch64", target_arch = "arm")) {
        0x8000 | 0x800
    } else {
        0x20000 | 0x800
    };
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(namespaced_path(file_path))
}

/// Opens a path, links followed, that is a regular file once open. A pipe or a device there, even
/// one swapped in after a check, neither holds the caller nor is read. Blocking.
pub fn open_regular_file(file_path: &str) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NONBLOCK.
        options.custom_flags(if cfg!(target_os = "linux") {
            0x800
        } else {
            0x0004
        });
    }
    let file = options.open(namespaced_path(file_path))?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(file)
}

/// Windows lacks these flags; the descriptor/path identity checks still apply.
#[cfg(not(unix))]
fn open_without_following(file_path: &str) -> std::io::Result<std::fs::File> {
    std::fs::File::open(namespaced_path(file_path))
}

#[cfg(not(windows))]
fn lstat(file_path: &str) -> std::io::Result<BigIntStats> {
    let info = std::fs::symlink_metadata(namespaced_path(file_path))?;
    Ok(make_bigint_stats(&info, info.is_file()))
}

/// Windows tells a file's identity only through a handle on it.
#[cfg(windows)]
fn lstat(file_path: &str) -> std::io::Result<BigIntStats> {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT: a link itself, not its target.
    let file = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(0x0200_0000 | 0x0020_0000)
        .open(namespaced_path(file_path))?;
    file_stats(&file)
}

#[cfg(not(windows))]
fn file_stats(file: &std::fs::File) -> std::io::Result<BigIntStats> {
    let info = file.metadata()?;
    Ok(make_bigint_stats(&info, info.is_file()))
}

#[cfg(windows)]
fn file_stats(file: &std::fs::File) -> std::io::Result<BigIntStats> {
    let info = file.metadata()?;
    let identity = winapi_util::file::information(file)?;
    let mut stats = make_bigint_stats(&info, info.is_file());
    stats.dev = identity.volume_serial_number();
    stats.ino = identity.file_index();
    Ok(stats)
}

pub fn media_file_revision(info: &BigIntStats) -> String {
    format!(
        "{}:{}:{}:{}:{}",
        info.dev, info.ino, info.size, info.mtime_ns, info.ctime_ns
    )
}

pub async fn read_file_revision(file_path: &str) -> Option<String> {
    let meta = tokio::fs::metadata(namespaced_path(file_path)).await.ok()?;
    let big = make_bigint_stats(&meta, meta.is_file());
    Some(media_file_revision(&big))
}

pub async fn read_media_file_header(
    file_path: &str,
    file: &OpenMediaFile,
    byte_count: usize,
) -> Result<Vec<u8>, MediaFileReadError> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let mut buf = vec![0u8; byte_count];
    let mut f = file
        .file
        .try_clone()
        .await
        .map_err(|e| MediaFileReadError {
            path: file_path.to_owned(),
            cause: e,
        })?;
    if let Err(e) = f.seek(std::io::SeekFrom::Start(0)).await {
        return Err(MediaFileReadError {
            path: file_path.to_owned(),
            cause: e,
        });
    }
    let n = match f.read(&mut buf).await {
        Ok(n) => n,
        Err(e) => {
            return Err(MediaFileReadError {
                path: file_path.to_owned(),
                cause: e,
            });
        }
    };
    buf.truncate(n);
    Ok(buf)
}

pub async fn stat_media_file(
    file_path: &str,
    file: &OpenMediaFile,
) -> Result<BigIntStats, MediaFileStatError> {
    file.file
        .metadata()
        .await
        .map(|m| make_bigint_stats(&m, m.is_file()))
        .map_err(|e| MediaFileStatError {
            path: file_path.to_owned(),
            cause: e,
        })
}

#[cfg(unix)]
fn blocking_read_at(file: &std::fs::File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    use std::os::unix::fs::FileExt;
    file.read_at(buf, offset)
}

#[cfg(windows)]
fn blocking_read_at(file: &std::fs::File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    use std::os::windows::fs::FileExt;
    file.seek_read(buf, offset)
}

#[cfg(not(any(unix, windows)))]
fn blocking_read_at(
    _file: &std::fs::File,
    _buf: &mut [u8],
    _offset: u64,
) -> std::io::Result<usize> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

pub struct MediaFileStream {
    pub start: u64,
    pub end: u64,
    file: Arc<std::fs::File>,
    position: u64,
    pending: Option<tokio::sync::oneshot::Receiver<std::io::Result<Vec<u8>>>>,
    buffered: Vec<u8>,
}

impl tokio::io::AsyncRead for MediaFileStream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if !this.buffered.is_empty() {
            let take = buf.remaining().min(this.buffered.len());
            if take == 0 {
                return std::task::Poll::Ready(Ok(()));
            }
            buf.put_slice(&this.buffered[..take]);
            this.buffered.drain(..take);
            this.position += take as u64;
            return std::task::Poll::Ready(Ok(()));
        }
        loop {
            if let Some(receiver) = this.pending.as_mut() {
                match std::pin::Pin::new(receiver).poll(cx) {
                    std::task::Poll::Pending => return std::task::Poll::Pending,
                    std::task::Poll::Ready(Ok(Ok(data))) => {
                        this.pending = None;
                        if data.is_empty() {
                            this.position = this.end.saturating_add(1);
                            return std::task::Poll::Ready(Ok(()));
                        }
                        let take = buf.remaining().min(data.len());
                        if take > 0 {
                            buf.put_slice(&data[..take]);
                            this.position += take as u64;
                        }
                        if take < data.len() {
                            this.buffered = data[take..].to_vec();
                        }
                        return std::task::Poll::Ready(Ok(()));
                    }
                    std::task::Poll::Ready(Ok(Err(error))) => {
                        this.pending = None;
                        return std::task::Poll::Ready(Err(error));
                    }
                    std::task::Poll::Ready(Err(_)) => {
                        this.pending = None;
                        return std::task::Poll::Ready(Err(std::io::Error::from(
                            std::io::ErrorKind::Other,
                        )));
                    }
                }
            }
            if this.position > this.end || buf.remaining() == 0 {
                return std::task::Poll::Ready(Ok(()));
            }
            let remaining = this.end - this.position + 1;
            let want = buf
                .remaining()
                .min(usize::try_from(remaining).unwrap_or(usize::MAX));
            let file = Arc::clone(&this.file);
            let offset = this.position;
            let (sender, receiver) = tokio::sync::oneshot::channel();
            tokio::task::spawn_blocking(move || {
                let mut data = vec![0u8; want];
                let result = blocking_read_at(&file, &mut data, offset).map(|read| {
                    data.truncate(read);
                    data
                });
                let _ = sender.send(result);
            });
            this.pending = Some(receiver);
        }
    }
}

pub async fn stream_media_file(
    file: &OpenMediaFile,
    offset: i128,
    bytes_to_read: i128,
) -> Option<MediaFileStream> {
    let start_i64 = offset;
    let end_i128 = offset + bytes_to_read - 1;
    if start_i64 < 0
        || end_i128 < 0
        || start_i64 > i128::from(i64::MAX)
        || end_i128 > i128::from(i64::MAX)
    {
        return None;
    }
    let start = start_i64 as i64;
    let end = end_i128 as i64;
    if !is_safe_integer(start) || !is_safe_integer(end) || start < 0 || end < start {
        return None;
    }
    let start = start as u64;
    let end = end as u64;
    let file = file.file.try_clone().await.ok()?.into_std().await;
    Some(MediaFileStream {
        start,
        end,
        file: Arc::new(file),
        position: start,
        pending: None,
        buffered: Vec::new(),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn error_messages_match_typescript() {
        let msg = format!(
            "{}",
            MediaFileOpenError {
                path: "/tmp/x".into(),
                cause: std::io::Error::other("cause"),
            }
        );
        assert_eq!(msg, "Failed to open media file '/tmp/x'.");

        let msg = format!(
            "{}",
            MediaFileReadError {
                path: "/tmp/x".into(),
                cause: std::io::Error::other("cause"),
            }
        );
        assert_eq!(msg, "Failed to read media file '/tmp/x'.");

        let msg = format!(
            "{}",
            MediaFileStatError {
                path: "/tmp/x".into(),
                cause: std::io::Error::other("cause"),
            }
        );
        assert_eq!(msg, "Failed to read metadata for media file '/tmp/x'.");
    }

    #[test]
    fn media_file_revision_format() {
        let info = BigIntStats {
            dev: 123,
            ino: 456,
            size: 789,
            mtime_ns: 1000,
            ctime_ns: 2000,
            is_file: true,
        };
        assert_eq!(media_file_revision(&info), "123:456:789:1000:2000");
    }

    #[tokio::test]
    async fn stream_media_file_validation() {
        let dummy_path = std::path::PathBuf::from("/tmp/dummy");
        // Need a file handle for dummy – create temp file
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let std_file = std::fs::File::open(tmp.path()).unwrap();
        let tokio_file = tokio::fs::File::from_std(std_file);
        let info = BigIntStats {
            dev: 1,
            ino: 2,
            size: 10,
            mtime_ns: 0,
            ctime_ns: 0,
            is_file: true,
        };
        let open = OpenMediaFile {
            file: tokio_file,
            info,
            path: dummy_path,
        };
        // valid
        let s = stream_media_file(&open, 0, 10).await.unwrap();
        assert_eq!(s.start, 0);
        assert_eq!(s.end, 9);

        // negative offset
        assert!(stream_media_file(&open, -1, 10).await.is_none());
        // end < start (bytes 0)
        assert!(stream_media_file(&open, 5, 0).await.is_none());
        // unsafe integer
        assert!(
            stream_media_file(&open, 9_007_199_254_740_992, 1)
                .await
                .is_none()
        );
        // start 0, bytes large but safe
        assert!(
            stream_media_file(&open, 0, 9_007_199_254_740_991)
                .await
                .is_some()
        );
    }

    #[tokio::test]
    async fn stream_media_file_reads_only_the_requested_range() {
        use std::io::Write;
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        tmp.write_all(b"0123456789abcdef").unwrap();
        tmp.flush().unwrap();
        let path_str = tmp.path().to_string_lossy().into_owned();
        let canonical = tokio::fs::canonicalize(&path_str)
            .await
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let opened = open_media_file(&canonical, None).await.unwrap().unwrap();
        let mut stream = stream_media_file(&opened, 2, 5).await.unwrap();
        assert_eq!(stream.start, 2);
        assert_eq!(stream.end, 6);
        let mut data = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut data)
            .await
            .unwrap();
        assert_eq!(data, b"23456");
    }

    #[tokio::test]
    async fn stream_media_file_interleaved_ranges_do_not_skew() {
        use std::io::Write;
        use tokio::io::AsyncReadExt;
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        tmp.write_all(b"abcdefghij").unwrap();
        tmp.flush().unwrap();
        let path_str = tmp.path().to_string_lossy().into_owned();
        let canonical = tokio::fs::canonicalize(&path_str)
            .await
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let opened = open_media_file(&canonical, None).await.unwrap().unwrap();
        let mut first = stream_media_file(&opened, 0, 3).await.unwrap();
        let mut second = stream_media_file(&opened, 4, 4).await.unwrap();
        let mut first_byte = [0u8; 1];
        let mut second_pair = [0u8; 2];
        first.read_exact(&mut first_byte).await.unwrap();
        assert_eq!(&first_byte, b"a");
        second.read_exact(&mut second_pair).await.unwrap();
        assert_eq!(&second_pair, b"ef");
        first.read_exact(&mut first_byte).await.unwrap();
        assert_eq!(&first_byte, b"b");
        second.read_exact(&mut second_pair).await.unwrap();
        assert_eq!(&second_pair, b"gh");
        first.read_exact(&mut first_byte).await.unwrap();
        assert_eq!(&first_byte, b"c");
        let mut first_rest = Vec::new();
        first.read_to_end(&mut first_rest).await.unwrap();
        assert!(first_rest.is_empty());
        let mut second_rest = Vec::new();
        second.read_to_end(&mut second_rest).await.unwrap();
        assert!(second_rest.is_empty());
        // The validated handle's own header read still works after streaming.
        let header = read_media_file_header(&canonical, &opened, 4)
            .await
            .unwrap();
        assert_eq!(header, b"abcd");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_revision_uses_ctime_ns_not_creation_time() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let path = tmp.path();
        let before_meta = std::fs::metadata(path).unwrap();
        let before = make_bigint_stats(&before_meta, before_meta.is_file());
        let mode = before_meta.permissions().mode() & 0o777;
        let changed_mode = if mode == 0o600 { 0o644 } else { 0o600 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(changed_mode)).unwrap();
        let after_meta = std::fs::metadata(path).unwrap();
        let after = make_bigint_stats(&after_meta, after_meta.is_file());
        assert_eq!(before.mtime_ns, after.mtime_ns);
        assert_ne!(
            before.ctime_ns, after.ctime_ns,
            "ctime must follow metadata changes, not the creation time"
        );
        let canonical = tokio::fs::canonicalize(path)
            .await
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let before_rev = read_file_revision(&canonical).await.unwrap();
        let mode_after = after_meta.permissions().mode() & 0o777;
        let changed_again = if mode_after == 0o600 { 0o644 } else { 0o600 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(changed_again)).unwrap();
        let after_rev = read_file_revision(&canonical).await.unwrap();
        assert_ne!(before_rev, after_rev);
    }

    #[tokio::test]
    async fn open_media_file_returns_none_for_missing() {
        // Non-existent file should return Err, not None – per TS, lstat failure goes to catch -> MediaFileOpenError
        let res = open_media_file("/nonexistent/path/xyz123", None).await;
        assert!(res.is_err());
        let err = res.unwrap_err();
        assert!(err.to_string().contains("/nonexistent/path/xyz123"));
    }

    #[tokio::test]
    async fn open_media_file_directory_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_string_lossy().into_owned();
        let res = open_media_file(&path, None).await.unwrap();
        // isFile false => None
        assert!(res.is_none());
    }

    #[tokio::test]
    async fn read_file_revision_null_for_missing() {
        let rev = read_file_revision("/nonexistent/xyz").await;
        assert!(rev.is_none());
    }

    #[tokio::test]
    async fn open_and_read_header() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        use std::io::Write;
        writeln!(tmp, "hello world").unwrap();
        let path_str = tmp.path().to_string_lossy().into_owned();
        let canonical = tokio::fs::canonicalize(&path_str)
            .await
            .unwrap()
            .to_string_lossy()
            .into_owned();
        // open using canonical path so realpath check passes
        let opened = open_media_file(&canonical, None).await.unwrap();
        assert!(opened.is_some());
        let opened = opened.unwrap();
        let header = read_media_file_header(&canonical, &opened, 5)
            .await
            .unwrap();
        assert_eq!(header, b"hello");
        let stat = stat_media_file(&canonical, &opened).await.unwrap();
        assert!(stat.size >= 5);
        let rev = media_file_revision(&stat);
        assert!(rev.contains(':'));
    }

    #[test]
    fn root_length_takes_what_node_takes_off() {
        for (path, windows, root) in [
            ("/a/b", false, "/"),
            (r"C:\a", true, r"C:\"),
            (r"\\nas\share\a", true, r"\\nas\share\"),
            (r"\\?\C:\a", true, r"\\?\C:\"),
        ] {
            assert_eq!(&path[..root_length(path, windows)], root, "{path}");
        }
    }

    #[test]
    fn reads_a_link_as_libuv_does() {
        let volume = r"\\?\Volume{0b1b3c2a-0000-0000-0000-100000000000}\";
        for (target, expected) in [
            (r"..\shots", Some(r"..\shots")),
            (r"C:\shots", Some(r"C:\shots")),
            (r"\\?\C:\shots.", Some(r"C:\shots.")),
            (r"\\?\UNC\nas\share", Some(r"\\nas\share")),
            (volume, None),
        ] {
            assert_eq!(link_target(target, true).as_deref(), expected);
            assert_eq!(link_target(target, false).as_deref(), Some(target));
        }
    }

    #[cfg(unix)]
    #[test]
    fn realpath_follows_links_and_stops_at_a_loop() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let real_root = root.path().canonicalize().unwrap();
        std::fs::create_dir(real_root.join("target")).unwrap();
        std::fs::write(real_root.join("target/file.png"), "x").unwrap();
        symlink("target", real_root.join("link")).unwrap();
        symlink("../link/file.png", real_root.join("target/again.png")).unwrap();
        symlink("loop", real_root.join("loop")).unwrap();
        let text = |path: std::path::PathBuf| path.to_string_lossy().into_owned();
        for given in [
            "link/file.png",
            "link/again.png",
            "link/../target/again.png",
        ] {
            assert_eq!(
                realpath_walk(&text(real_root.join(given))).unwrap(),
                text(real_root.join("target/file.png")),
                "{given}"
            );
        }
        for (missing, kind) in [
            ("none.png", Some(std::io::ErrorKind::NotFound)),
            ("target/file.png/x", Some(std::io::ErrorKind::NotADirectory)),
            ("loop", None),
        ] {
            let error = realpath_walk(&text(real_root.join(missing))).unwrap_err();
            assert!(
                kind.is_none_or(|kind| error.cause.kind() == kind),
                "{error:?}"
            );
        }
    }

    #[tokio::test]
    async fn opens_only_the_file_with_the_signed_identity_at_its_own_path() {
        let root = tempfile::tempdir().unwrap();
        let real_root = realpath_walk(&root.path().to_string_lossy()).unwrap();
        let path = std::path::Path::new(&real_root).join("a.png");
        std::fs::write(&path, "one").unwrap();
        let path = path.to_string_lossy().into_owned();
        let info = open_media_file(&path, None).await.unwrap().unwrap().info;
        assert_ne!(info.ino, 0);
        let identity = |inode: u64| {
            Some(FileIdentity {
                device: info.dev.to_string(),
                inode: inode.to_string(),
            })
        };
        assert!(
            open_media_file(&path, identity(info.ino))
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            open_media_file(&path, identity(info.ino + 1))
                .await
                .unwrap()
                .is_none()
        );
        let other_volume = Some(FileIdentity {
            device: (info.dev + 1).to_string(),
            inode: info.ino.to_string(),
        });
        assert!(
            open_media_file(&path, other_volume)
                .await
                .unwrap()
                .is_none()
        );
    }
}
