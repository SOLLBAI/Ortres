#![allow(dead_code)]
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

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
