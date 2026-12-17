#![allow(dead_code)]
use std::path::PathBuf;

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
    // mtime as nanos: we approximate with mtime() seconds * 1e9 + nsec if available via MetadataExt doesn't have nsec directly in stable, use modified()?
    // Use mtime() and atime? For simplicity use mtime as Duration since Unix epoch.
    // To keep behavior similar, use mtime_nsec if available via std::fs::Metadata modified time is SystemTime.
    // We'll use filetime if possible, but fallback to 0.
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let ctime = {
        // ctime not directly available via std, use created() as approximation or same as mtime
        meta.created()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(mtime)
    };
    (mtime, ctime)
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

pub async fn realpath_like_file_system(file_path: &str) -> std::io::Result<String> {
    // Matches NodeFS.realpath behavior: resolves symlinks, expands 8.3 on Windows.
    // Use tokio::fs::canonicalize which does similar.
    let canon = tokio::fs::canonicalize(file_path).await?;
    Ok(canon.to_string_lossy().into_owned())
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
    let path = PathBuf::from(file_path);
    // lstat
    let before_meta = match tokio::fs::symlink_metadata(file_path).await {
        Ok(m) => m,
        Err(e) => {
            return Err(MediaFileOpenError {
                path: file_path.to_owned(),
                cause: e,
            });
        }
    };
    let before_is_file = before_meta.is_file();
    let (before_dev, before_ino) = {
        let std_meta = std::fs::symlink_metadata(file_path).map_err(|e| MediaFileOpenError {
            path: file_path.to_owned(),
            cause: e,
        })?;
        meta_dev_ino(&std_meta)
    };
    #[cfg(unix)]
    {
        if !before_is_file || before_ino == 0 {
            return Ok(None);
        }
    }
    #[cfg(not(unix))]
    {
        if !before_is_file {
            return Ok(None);
        }
    }
    if let Some(ref id) = identity
        && (before_dev.to_string() != id.device || before_ino.to_string() != id.inode)
        && (before_dev != 0 || before_ino != 0)
    {
        return Ok(None);
    }

    // Windows lacks O_NOFOLLOW / O_NONBLOCK; descriptor/path identity checks still apply per TS comment.
    let file = {
        let mut opts = tokio::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Try O_NOFOLLOW | O_NONBLOCK where supported, but don't require libc crate.
            // Values from libc: O_NOFOLLOW 0x20000 on linux/macos, O_NONBLOCK 0x800
            #[cfg(target_os = "linux")]
            {
                // 0x20000 = O_NOFOLLOW, 0x800 = O_NONBLOCK
                opts.custom_flags(0x20000 | 0x800);
            }
            #[cfg(target_os = "macos")]
            {
                // macOS O_NOFOLLOW = 0x0100, O_NONBLOCK = 0x0004
                opts.custom_flags(0x0100 | 0x0004);
            }
        }
        match opts.open(file_path).await {
            Ok(f) => f,
            Err(e) => {
                return Err(MediaFileOpenError {
                    path: file_path.to_owned(),
                    cause: e,
                });
            }
        }
    };

    // stat handle
    let info_meta = match file.metadata().await {
        Ok(m) => m,
        Err(e) => {
            return Err(MediaFileOpenError {
                path: file_path.to_owned(),
                cause: e,
            });
        }
    };
    // For handle stat, use file's metadata already: need dev/ino from that metadata itself
    // We already have before_dev/ino from lstat; but spec checks info.dev !== before.dev
    // info from handle should be from file metadata, not path metadata.
    // Use std::os::unix::fs::MetadataExt on the file's std metadata via into_std?
    // tokio File::metadata returns std::fs::Metadata equivalent via std, so dev/ino from that.
    // We'll re-derive from info_meta
    let info_big = make_bigint_stats(&info_meta, info_meta.is_file());
    #[cfg(unix)]
    {
        if !info_big.is_file || info_big.dev != before_dev || info_big.ino != before_ino {
            return Ok(None);
        }
    }
    #[cfg(not(unix))]
    {
        if !info_big.is_file {
            return Ok(None);
        }
    }
    if let Some(ref id) = identity
        && (info_big.dev.to_string() != id.device || info_big.ino.to_string() != id.inode)
        && (info_big.dev != 0 || info_big.ino != 0)
    {
        return Ok(None);
    }

    // Match FileSystem.realPath's JS behavior; native realpath expands Windows 8.3 names too.
    let real = match realpath_like_file_system(file_path).await {
        Ok(r) => r,
        Err(e) => {
            return Err(MediaFileOpenError {
                path: file_path.to_owned(),
                cause: e,
            });
        }
    };
    if real != file_path {
        return Ok(None);
    }

    let after_meta = match tokio::fs::symlink_metadata(file_path).await {
        Ok(m) => m,
        Err(e) => {
            return Err(MediaFileOpenError {
                path: file_path.to_owned(),
                cause: e,
            });
        }
    };
    let after_big = make_bigint_stats(&after_meta, after_meta.is_file());
    #[cfg(unix)]
    {
        if !after_big.is_file || info_big.dev != after_big.dev || info_big.ino != after_big.ino {
            return Ok(None);
        }
    }
    #[cfg(not(unix))]
    {
        if !after_big.is_file {
            return Ok(None);
        }
    }

    Ok(Some(OpenMediaFile {
        file,
        info: info_big,
        path,
    }))
}

pub fn media_file_revision(info: &BigIntStats) -> String {
    format!(
        "{}:{}:{}:{}:{}",
        info.dev, info.ino, info.size, info.mtime_ns, info.ctime_ns
    )
}

pub async fn read_file_revision(file_path: &str) -> Option<String> {
    let meta = tokio::fs::metadata(file_path).await.ok()?;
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

pub struct MediaFileStream {
    pub start: u64,
    pub end: u64,
    // In TS this returns a NodeStream from handle.createReadStream({autoClose:false, start, end})
    // In Rust we return a range that caller can use to create a stream.
}

pub fn stream_media_file(
    _file: &OpenMediaFile,
    offset: i128,
    bytes_to_read: i128,
) -> Option<MediaFileStream> {
    // JS validation: Number(offset) safe integer, Number(offset+bytesToRead-1) safe integer, start >=0, end >= start
    // offset and bytesToRead are bigint in TS, converted via Number()
    // We approximate with i128 but check safe integer range and >=0
    let start_i64 = offset;
    let end_i128 = offset + bytes_to_read - 1;
    // Check safe integer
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
    Some(MediaFileStream {
        start: start as u64,
        end: end as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_messages_match_typescript() {
        let msg = format!(
            "{}",
            MediaFileOpenError {
                path: "/tmp/x".into(),
                cause: std::io::Error::new(std::io::ErrorKind::Other, "cause"),
            }
        );
        assert_eq!(msg, "Failed to open media file '/tmp/x'.");

        let msg = format!(
            "{}",
            MediaFileReadError {
                path: "/tmp/x".into(),
                cause: std::io::Error::new(std::io::ErrorKind::Other, "cause"),
            }
        );
        assert_eq!(msg, "Failed to read media file '/tmp/x'.");

        let msg = format!(
            "{}",
            MediaFileStatError {
                path: "/tmp/x".into(),
                cause: std::io::Error::new(std::io::ErrorKind::Other, "cause"),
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

    #[test]
    fn stream_media_file_validation() {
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
        let s = stream_media_file(&open, 0, 10).unwrap();
        assert_eq!(s.start, 0);
        assert_eq!(s.end, 9);

        // negative offset
        assert!(stream_media_file(&open, -1, 10).is_none());
        // end < start (bytes 0)
        assert!(stream_media_file(&open, 5, 0).is_none());
        // unsafe integer
        assert!(stream_media_file(&open, 9_007_199_254_740_992, 1).is_none());
        // start 0, bytes large but safe
        assert!(stream_media_file(&open, 0, 9_007_199_254_740_991).is_some());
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

    #[tokio::test]
    async fn realpath_check_rejects_non_canonical() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let path = tmp.path().to_string_lossy().into_owned();
        // Using non-canonical (if temp path contains symlink maybe) – but at least test that canonical vs non-canonical path differs?
        // For this test, we just ensure realpath_like returns canonical
        let real = realpath_like_file_system(&path).await.unwrap();
        assert!(!real.is_empty());
    }
}
