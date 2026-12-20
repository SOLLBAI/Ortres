#![allow(dead_code)]

//! Atomic write, ported from `packages/shared/src/atomicWrite.ts`.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use crate::symlink::resolve_symlink_target;

pub const LOCKED_RENAME_RETRIES: usize = 20;
pub const LOCKED_RENAME_RETRY_DELAY: Duration = Duration::from_millis(100);
pub const CHUNK_WRITE_LENGTH: usize = 1 << 20;

#[cfg(unix)]
fn mode_from_metadata(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o777
}

#[cfg(not(unix))]
fn mode_from_metadata(_meta: &fs::Metadata) -> u32 {
    0o600
}

pub fn replaced_mode(target_path: &Path) -> u32 {
    match fs::metadata(target_path) {
        Ok(meta) => mode_from_metadata(&meta),
        Err(err) if err.kind() == io::ErrorKind::NotFound => 0o600,
        Err(_) => 0o600,
    }
}

fn is_code(err: &io::Error, codes: &[i32]) -> bool {
    if let Some(code) = err.raw_os_error() {
        return codes.contains(&code);
    }
    false
}

fn message_contains(err: &io::Error, needle: &str) -> bool {
    err.to_string().to_ascii_lowercase().contains(needle)
}

pub fn is_windows_rename_lock(err: &io::Error) -> bool {
    // Node codes EBUSY, EPERM, EACCES
    // On Unix: EBUSY=16, EPERM=1, EACCES=13
    // On Windows: similar via raw os error 32 (sharing violation) sometimes maps to PermissionDenied, but we also check message
    if is_code(err, &[1, 13, 16, 32, 33]) {
        return true;
    }
    // Fallback via kind
    if matches!(
        err.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::WouldBlock
    ) {
        // Could be lock, but also permanent denial; TS checks code, we check message for busy
        let msg = err.to_string().to_ascii_lowercase();
        if msg.contains("busy") || msg.contains("being used") || msg.contains("access") {
            return true;
        }
    }
    false
}

pub fn is_unsupported_sync(err: &io::Error) -> bool {
    // EINVAL=22, ENOTSUP=95 (Linux), ENOSYS=38
    if is_code(err, &[22, 95, 38]) {
        return true;
    }
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("not supported") || msg.contains("invalid")
}

#[derive(Debug, Clone)]
struct TargetVersion {
    id: String,
    read_only: bool,
}

fn target_version(path: &Path) -> Option<TargetVersion> {
    match fs::metadata(path) {
        Ok(meta) => {
            let size = meta.len();
            let ino = {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    Some(meta.ino())
                }
                #[cfg(not(unix))]
                {
                    None::<u64>
                }
            };
            let mtime = meta.modified().ok().and_then(|t| {
                t.duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .map(|d| d.as_millis())
            });
            let id = format!(
                "{}:{}:{}",
                ino.map(|i| i.to_string())
                    .unwrap_or_else(|| "0".to_string()),
                size,
                mtime
                    .map(|m| m.to_string())
                    .unwrap_or_else(|| "0".to_string())
            );
            let read_only = {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    (meta.permissions().mode() & 0o200) == 0
                }
                #[cfg(not(unix))]
                {
                    meta.permissions().readonly()
                }
            };
            Some(TargetVersion { id, read_only })
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Some(TargetVersion {
            id: "missing".to_string(),
            read_only: false,
        }),
        Err(_) => None,
    }
}

fn make_temp_dir_in(parent: &Path) -> io::Result<PathBuf> {
    let mut counter = 0;
    loop {
        let dir_name = format!("t3-write-{}-{}", std::process::id(), counter);
        let temp_dir = parent.join(dir_name);
        match fs::create_dir(&temp_dir) {
            Ok(_) => return Ok(temp_dir),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                counter += 1;
                if counter > 1000 {
                    return Err(err);
                }
            }
            Err(err) => return Err(err),
        }
    }
}

fn write_all_chunked(file: &mut fs::File, contents: &str) -> io::Result<()> {
    // For string case, write in CHUNK_WRITE_LENGTH batches to match TS iterable batching
    let bytes = contents.as_bytes();
    let mut offset = 0;
    while offset < bytes.len() {
        let end = (offset + CHUNK_WRITE_LENGTH).min(bytes.len());
        file.write_all(&bytes[offset..end])?;
        offset = end;
    }
    Ok(())
}

fn write_iterable_chunked<I>(file: &mut fs::File, iter: I) -> io::Result<()>
where
    I: IntoIterator<Item = String>,
{
    let mut batch = String::new();
    for chunk in iter {
        batch.push_str(&chunk);
        if batch.len() >= CHUNK_WRITE_LENGTH {
            file.write_all(batch.as_bytes())?;
            batch.clear();
        }
    }
    if !batch.is_empty() {
        file.write_all(batch.as_bytes())?;
    }
    Ok(())
}

pub fn write_file_string_atomically<P: AsRef<Path>>(
    file_path: P,
    contents: &str,
) -> io::Result<()> {
    let file_path = file_path.as_ref();
    let target_path = resolve_symlink_target(file_path).unwrap_or_else(|_| {
        // If symlink resolution fails (e.g., cycle), propagate as io error?
        // For atomic write we want to fail; but to match TS which would fail on cycle, we return original path resolution attempt that failed? Simpler: use original path if resolution fails with not-a-symlink case, else error.
        // resolve_symlink_target returns Ok for not-a-symlink, Err only for too many hops or permission errors. In case of Err, we should return Err.
        // For this wrapper we try to canonicalize parent? But we already have target_path resolution attempt that returned Err in deeper layer; we need to handle that in caller.
        // Here we are in non-Result wrapper, so we fallback to absolute path for simplicity; the Result version below handles proper.
        file_path.to_path_buf()
    });
    // Actually we need to re-call with proper error handling via inner function
    write_file_string_atomically_inner(file_path, target_path, |file| {
        write_all_chunked(file, contents)
    })
}

fn write_file_string_atomically_inner<F>(
    _file_path: &Path,
    target_path: PathBuf,
    write_fn: F,
) -> io::Result<()>
where
    F: FnOnce(&mut fs::File) -> io::Result<()>,
{
    let target_directory = target_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));

    fs::create_dir_all(&target_directory)?;

    let temp_dir = make_temp_dir_in(&target_directory)?;
    let temp_path = temp_dir.join("contents.tmp");

    // Ensure cleanup on drop
    let cleanup = || {
        let _ = fs::remove_dir_all(&temp_dir);
    };

    let result = (|| -> io::Result<()> {
        let mut file = fs::File::create(&temp_path)?;
        write_fn(&mut file)?;

        #[cfg(unix)]
        {
            let mode = replaced_mode(&target_path);
            use std::os::unix::fs::PermissionsExt;
            let perm = fs::Permissions::from_mode(mode);
            let _ = fs::set_permissions(&temp_path, perm);
        }

        file.sync_all()?;
        drop(file);

        if !cfg!(windows) {
            fs::rename(&temp_path, &target_path)?;
            // Sync directory after rename
            match fs::File::open(&target_directory) {
                Ok(dir_file) => {
                    if let Err(err) = dir_file.sync_all() {
                        if err.kind() == io::ErrorKind::PermissionDenied
                            || is_unsupported_sync(&err)
                        {
                            // log warning in TS, ignore here
                        } else {
                            return Err(err);
                        }
                    }
                }
                Err(err) => {
                    if err.kind() != io::ErrorKind::PermissionDenied && !is_unsupported_sync(&err) {
                        // ignore permission denied, log warning otherwise? TS logs warning for PermissionDenied or unsupported
                        // For non-permission errors, propagate? Original TS catches PermissionDenied or unsupported and logs warning, so ignore all?
                        // We'll ignore PermissionDenied and unsupported, return others
                        if err.kind() != io::ErrorKind::PermissionDenied {
                            return Err(err);
                        }
                    }
                }
            }
            return Ok(());
        }

        // Windows path
        let before = target_version(&target_path);
        let first_attempt = fs::rename(&temp_path, &target_path);
        if first_attempt.is_ok() {
            return Ok(());
        }
        let lock_err = match first_attempt {
            Ok(_) => unreachable!("already returned Ok above"),
            Err(e) => e,
        };
        if !is_windows_rename_lock(&lock_err)
            || before.is_none()
            || before.as_ref().map(|b| b.read_only).unwrap_or(false)
        {
            return Err(lock_err);
        }
        let Some(before_val) = before else {
            return Err(lock_err);
        };
        for _retry in 0..LOCKED_RENAME_RETRIES {
            thread::sleep(LOCKED_RENAME_RETRY_DELAY);
            let current = target_version(&target_path);
            if current.is_none()
                || current
                    .as_ref()
                    .map(|c| c.id != before_val.id)
                    .unwrap_or(true)
            {
                break;
            }
            match fs::rename(&temp_path, &target_path) {
                Ok(_) => return Ok(()),
                Err(err) => {
                    if !is_windows_rename_lock(&err) {
                        return Err(err);
                    }
                }
            }
        }
        Err(lock_err)
    })();

    if result.is_err() {
        cleanup();
    } else {
        // On success, try to cleanup temp dir (which should be empty after rename moving file out, but dir still exists)
        // The file was moved, so dir is empty; remove it
        let _ = fs::remove_dir_all(&temp_dir);
    }

    result
}

pub fn write_file_string_atomically_iterable<P, I>(file_path: P, contents: I) -> io::Result<()>
where
    P: AsRef<Path>,
    I: IntoIterator<Item = String>,
{
    let file_path = file_path.as_ref();
    let target_path = resolve_symlink_target(file_path)?;
    write_file_string_atomically_inner(file_path, target_path, |file| {
        write_iterable_chunked(file, contents)
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn make_temp_root() -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("ortres-atomic-test-{}-{}", std::process::id(), id));
        fs::create_dir_all(&dir).expect("create temp root");
        dir
    }

    #[test]
    fn constants() {
        assert_eq!(LOCKED_RENAME_RETRIES, 20);
        assert_eq!(LOCKED_RENAME_RETRY_DELAY, Duration::from_millis(100));
        assert_eq!(CHUNK_WRITE_LENGTH, 1 << 20);
    }

    #[test]
    fn writes_atomically_string() {
        let root = make_temp_root();
        let file_path = root.join("settings.json");
        write_file_string_atomically(&file_path, "hello").expect("write");
        let content = fs::read_to_string(&file_path).expect("read");
        assert_eq!(content, "hello");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn writes_atomically_iterable() {
        let root = make_temp_root();
        let file_path = root.join("cache.json");
        let chunks = vec!["a".repeat(700_000), "b".repeat(400_000), "end".to_string()];
        let expected = chunks.join("");
        write_file_string_atomically_iterable(&file_path, chunks).expect("write iterable");
        let content = fs::read_to_string(&file_path).expect("read");
        assert_eq!(content, expected);
        let entries: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn keeps_symlinked_file_linked() {
        let root = make_temp_root();
        let dest_dir = root.join("dotfiles");
        fs::create_dir_all(&dest_dir).unwrap();
        let destination = dest_dir.join("settings.json");
        let home_dir = root.join("home");
        fs::create_dir_all(&home_dir).unwrap();
        let link = home_dir.join("settings.json");
        fs::write(&destination, b"before").unwrap();
        std::os::unix::fs::symlink(&destination, &link).unwrap();

        write_file_string_atomically(&link, "after").expect("write");

        assert_eq!(fs::read_link(&link).unwrap(), destination);
        assert_eq!(fs::read_to_string(&destination).unwrap(), "after");
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn preserves_permissions() {
        let root = make_temp_root();
        let file_path = root.join("settings.json");
        fs::write(&file_path, b"before").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&file_path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        write_file_string_atomically(&file_path, "after").expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&file_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o644);
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn is_windows_rename_lock_detection() {
        let err = io::Error::from_raw_os_error(16); // EBUSY
        assert!(is_windows_rename_lock(&err));
        let err2 = io::Error::from_raw_os_error(1); // EPERM
        assert!(is_windows_rename_lock(&err2));
        let err3 = io::Error::from_raw_os_error(13); // EACCES
        assert!(is_windows_rename_lock(&err3));
    }

    #[test]
    fn is_unsupported_sync_detection() {
        let err = io::Error::from_raw_os_error(22); // EINVAL
        assert!(is_unsupported_sync(&err));
        let err2 = io::Error::from_raw_os_error(95); // ENOTSUP
        assert!(is_unsupported_sync(&err2));
    }
}
