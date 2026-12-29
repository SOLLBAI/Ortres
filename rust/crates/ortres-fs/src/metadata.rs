//! `filesystem.getMetadata`, ported from `metadataForPath` in
//! `apps/server/src/workspace/WorkspaceFileSystem.ts`, with `toHostDrivePath`
//! (`workspace/hostDrivePath.ts`) and `makeIsServerInternalPath` (`auth/serverInternalPaths.ts`).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use ortres_paths::{expand_home_path, is_network_path};

use crate::mime::file_header_mime_type;
use crate::read_file::root_length;

/// One entry of `FilesystemGetMetadataResult`; `None` in the result means missing or refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryMetadata {
    File {
        byte_length: u64,
        mime_type: Option<&'static str>,
    },
    Directory,
    Other,
}

/// The server's own state folders, from `ServerConfig`.
#[derive(Debug, Clone)]
pub struct ServerDirs {
    pub state_dir: PathBuf,
    pub secrets_dir: PathBuf,
    pub mtls_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct MetadataHost {
    pub home: String,
    pub server: ServerDirs,
}

/// Answers each requested path in order; a repeated path is looked up once.
pub fn get_metadata(paths: &[String], host: &MetadataHost) -> Vec<Option<EntryMetadata>> {
    let mut seen: HashMap<&str, Option<EntryMetadata>> = HashMap::new();
    paths
        .iter()
        .map(|path| {
            seen.entry(path.as_str())
                .or_insert_with(|| metadata_for_path(path, host))
                .clone()
        })
        .collect()
}

fn metadata_for_path(requested: &str, host: &MetadataHost) -> Option<EntryMetadata> {
    let expanded = expand_home_path(&to_host_drive_path(requested), &host.home);
    // Touching a network path makes Windows sign in to its host with the user's NTLM credentials.
    if !is_node_absolute(&expanded) || is_network_path(&expanded) {
        return None;
    }
    let fs_path = namespaced_path(&expanded);
    let stat = fs::metadata(&fs_path).ok()?;
    // Server state files answer like missing paths, as readFile refuses them.
    if is_server_internal_path(&fs_path, &host.server) {
        return None;
    }
    if stat.is_dir() {
        return Some(EntryMetadata::Directory);
    }
    if !stat.is_file() {
        return Some(EntryMetadata::Other);
    }
    let mime_type = if extname_is_empty(&expanded) && stat.len() > 0 {
        read_header_mime_type(&fs_path)
    } else {
        None
    };
    Some(EntryMetadata::File {
        byte_length: stat.len(),
        mime_type,
    })
}

/// Node's `fs` calls go through `path.toNamespacedPath`: on Windows a resolved `\\\\?\\` path,
/// so Win32 does not strip trailing dots and spaces (`notes.txt.` is not `notes.txt`).
#[cfg(windows)]
pub fn namespaced_path(absolute: &str) -> PathBuf {
    let mut resolved = ortres_paths::normalize_win32_path(absolute);
    if resolved.starts_with('\\') && !resolved.starts_with("\\\\") {
        // A rooted path without a drive takes the current one, as `path.resolve` does.
        let cwd = std::env::current_dir().unwrap_or_default();
        let cwd = strip_verbatim(&cwd.to_string_lossy());
        resolved = format!("{}{resolved}", cwd.get(..2).unwrap_or("C:"));
    }
    // Already in that form, or a device: `\\?\D:` without its last separator is not a folder.
    if resolved.starts_with(r"\\?\") || resolved.starts_with(r"\\.\") {
        return PathBuf::from(resolved);
    }
    if resolved.len() > 3 {
        resolved.truncate(resolved.trim_end_matches('\\').len());
    }
    match resolved.strip_prefix("\\\\") {
        Some(unc) => PathBuf::from(format!(r"\\?\UNC\{unc}")),
        None => PathBuf::from(format!(r"\\?\{resolved}")),
    }
}

#[cfg(not(windows))]
pub fn namespaced_path(absolute: &str) -> PathBuf {
    PathBuf::from(absolute)
}

fn read_header_mime_type(path: &Path) -> Option<&'static str> {
    let file = File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut header = Vec::with_capacity(512);
    file.take(512).read_to_end(&mut header).ok()?;
    file_header_mime_type(&header)
}

pub(crate) fn is_sep(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

/// Node's `path.isAbsolute` for this platform.
pub(crate) fn is_node_absolute(path: &str) -> bool {
    let mut chars = path.chars();
    match chars.next() {
        Some(c) if is_sep(c) => true,
        Some(c) if cfg!(windows) && c.is_ascii_alphabetic() => {
            chars.next() == Some(':') && chars.next().is_some_and(is_sep)
        }
        _ => false,
    }
}

/// Node's `path.extname(path) === ""`: no dot, a leading dot (`.bashrc`), or `..`.
fn extname_is_empty(path: &str) -> bool {
    let trimmed = path.trim_end_matches(is_sep);
    let base = trimmed.rsplit(is_sep).next().unwrap_or(trimmed);
    match base.rfind('.') {
        None | Some(0) => true,
        Some(_) => base == "..",
    }
}

/// Git Bash, which runs Claude Code's Bash tool on Windows, prints `C:\x` as `/c/x`.
#[cfg(windows)]
pub fn to_host_drive_path(requested: &str) -> String {
    let bytes = requested.as_bytes();
    let is_drive = bytes.len() >= 2
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && (bytes.len() == 2 || bytes[2] == b'/');
    if !is_drive {
        return requested.to_string();
    }
    let rest = requested.get(3..).unwrap_or("");
    format!("{}:/{rest}", char::from(bytes[1].to_ascii_uppercase()))
}

/// WSL mounts Windows drives under a configurable automount root, so only `wslpath` knows where.
#[cfg(target_os = "linux")]
pub fn to_host_drive_path(requested: &str) -> String {
    if !ortres_paths::is_windows_drive_path(requested) || requested.contains('\0') {
        return requested.to_string();
    }
    let mut wslpath = std::process::Command::new("wslpath");
    wslpath.args(["-u", requested]);
    let output = output_within(wslpath, std::time::Duration::from_secs(1)).unwrap_or_default();
    let linux_path = output.strip_suffix('\n').unwrap_or(&output);
    if linux_path.starts_with('/') {
        linux_path.to_string()
    } else {
        requested.to_string()
    }
}

/// What a command prints, or `None` when it cannot start or runs longer; then it is killed.
#[cfg(target_os = "linux")]
fn output_within(mut command: std::process::Command, limit: std::time::Duration) -> Option<String> {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut output = String::new();
    child.stdout.take()?.read_to_string(&mut output).ok()?;
    Some(output)
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn to_host_drive_path(requested: &str) -> String {
    requested.to_string()
}

/// Node's native `realpath`, falling back to `path.resolve` for a path that does not exist.
fn real_path(path: &Path) -> String {
    let resolved = fs::canonicalize(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf());
    strip_verbatim(&resolved.to_string_lossy())
}

/// `canonicalize` on Windows returns `\\?\C:\x` or `\\?\UNC\srv\x`; Node prints `C:\x`, `\\srv\x`.
pub fn strip_verbatim(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}

/// `isWithinRoot`: Node's `path.relative` compares Windows paths case-insensitively.
pub fn is_within_root(candidate: &str, root: &str) -> bool {
    let fold = |value: &str| {
        let trimmed = value.trim_end_matches(is_sep);
        let value = if trimmed.is_empty() { value } else { trimmed };
        if cfg!(windows) {
            value.replace('/', "\\").to_lowercase()
        } else {
            value.to_string()
        }
    };
    let (candidate, root) = (fold(candidate), fold(root));
    if candidate == root {
        return true;
    }
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let prefix = if root.ends_with(sep) {
        root
    } else {
        format!("{root}{sep}")
    };
    candidate.starts_with(&prefix)
}

pub fn is_server_internal_path(path: &Path, dirs: &ServerDirs) -> bool {
    let file = real_path(path);
    let state_dir = real_path(&dirs.state_dir);
    let parent_and_name = file.rfind(is_sep).map(|index| {
        (
            &file[..index.max(root_length(&file).min(file.len()))],
            &file[index + 1..],
        )
    });
    // The same folders have other names on a share of this machine, which Node does not notice.
    if is_network_path(&file) && is_shared_state(&file, dirs) {
        return true;
    }
    is_within_root(&file, &real_path(&dirs.secrets_dir))
        || is_within_root(&file, &real_path(&dirs.mtls_dir))
        || parent_and_name
            .is_some_and(|(parent, name)| parent == state_dir && name.contains(".sqlite"))
        // macOS does not resolve `/dev/fd/N` to the open file's path.
        || is_within_root(&file, &real_path(Path::new("/dev/fd")))
}

/// Whether `file`, a path on a share, is one of the server's own state files. A share does not say
/// which local folder it is, so a folder is known by its name and when it was made; the root of a
/// share, which may be named anything, by the second alone.
#[cfg(windows)]
fn is_shared_state(file: &str, dirs: &ServerDirs) -> bool {
    use std::os::windows::fs::MetadataExt;

    let created = |folder: &Path| {
        let stat = fs::metadata(folder).ok().filter(fs::Metadata::is_dir)?;
        Some(stat.creation_time()).filter(|created| *created != 0)
    };
    let is_same = |folder: &Path, own: &Path| {
        let name = folder.file_name();
        name.is_none_or(|name| {
            own.file_name()
                .is_some_and(|own| own.eq_ignore_ascii_case(name))
        }) && created(own)
            .is_some_and(|made| created(&namespaced_path(&folder.to_string_lossy())) == Some(made))
    };
    let is_database = file.rsplit('\\').next().unwrap_or(file).contains(".sqlite");
    let mut folders = Path::new(file).ancestors().skip(1);
    let holds_databases = folders
        .clone()
        .next()
        .is_some_and(|folder| is_database && is_same(folder, &dirs.state_dir));
    holds_databases
        || folders
            .any(|folder| is_same(folder, &dirs.secrets_dir) || is_same(folder, &dirs.mtls_dir))
}

#[cfg(not(windows))]
fn is_shared_state(_file: &str, _dirs: &ServerDirs) -> bool {
    false
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn extname_matches_node() {
        for (path, empty) in [
            ("/a/.bashrc", true),
            ("/a/..foo", false),
            ("/a/foo.", false),
            ("/a/a.b.c", false),
            ("/a/Makefile", true),
            ("/a/dir.d/Makefile", true),
            ("/a/...", false),
            ("/a/..", true),
        ] {
            assert_eq!(extname_is_empty(path), empty, "{path}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn maps_git_bash_drive_paths() {
        assert_eq!(to_host_drive_path("/c/x/y"), "C:/x/y");
        assert_eq!(to_host_drive_path("/d"), "D:/");
        assert_eq!(to_host_drive_path("/c:"), "/c:");
        assert_eq!(to_host_drive_path("/cd/x"), "/cd/x");
        assert_eq!(to_host_drive_path("C:\\x"), "C:\\x");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stops_a_drive_path_conversion_that_hangs() {
        use std::process::Command;
        use std::time::{Duration, Instant};

        let started = Instant::now();
        let mut hangs = Command::new("sleep");
        hangs.arg("60");
        assert_eq!(output_within(hangs, Duration::from_millis(50)), None);
        assert!(started.elapsed() < Duration::from_secs(30));
        let mut prints = Command::new("echo");
        prints.arg("/mnt/c/x");
        let output = output_within(prints, Duration::from_secs(30));
        assert_eq!(output.as_deref(), Some("/mnt/c/x\n"));
    }

    #[cfg(windows)]
    #[test]
    fn names_a_path_as_node_hands_it_to_windows() {
        for (path, expected) in [
            (r"C:\x\notes.txt.", r"\\?\C:\x\notes.txt."),
            ("C:/x/", r"\\?\C:\x"),
            (r"C:\", r"\\?\C:\"),
            (r"\\nas\share\x", r"\\?\UNC\nas\share\x"),
            (r"\\?\D:\x", r"\\?\D:\x"),
            // Node drops the last separator here, which asks for the drive's device.
            (r"\\?\D:\", r"\\?\D:\"),
            (r"\\.\pipe\x", r"\\.\pipe\x"),
        ] {
            assert_eq!(namespaced_path(path), PathBuf::from(expected), "{path}");
        }
    }

    #[test]
    fn within_root_is_by_whole_segments() {
        let root = if cfg!(windows) {
            "C:\\s\\secrets"
        } else {
            "/s/secrets"
        };
        let sep = if cfg!(windows) { "\\" } else { "/" };
        assert!(is_within_root(root, root));
        assert!(is_within_root(&format!("{root}{sep}k"), root));
        assert!(!is_within_root(&format!("{root}-old{sep}k"), root));
    }

    #[cfg(windows)]
    #[test]
    fn within_root_ignores_case_on_windows() {
        assert!(is_within_root("c:\\S\\Secrets\\k", "C:\\s\\secrets"));
        assert!(is_within_root("C:\\x", "C:\\"));
    }

    #[test]
    fn refuses_server_state_and_reads_other_files() {
        let base = tempfile::tempdir().expect("base");
        let state_dir = base.path().join("userdata");
        fs::create_dir_all(state_dir.join("secrets")).expect("secrets");
        fs::write(state_dir.join("secrets").join("key"), b"k").expect("key");
        fs::write(state_dir.join("statev2.sqlite"), b"db").expect("db");
        fs::write(state_dir.join("notes"), b"%PDF-1.7").expect("notes");
        let host = MetadataHost {
            home: base.path().to_string_lossy().into_owned(),
            server: ServerDirs {
                secrets_dir: state_dir.join("secrets"),
                mtls_dir: state_dir.join("mtls"),
                state_dir: state_dir.clone(),
            },
        };
        let path = |rel: &str| state_dir.join(rel).to_string_lossy().into_owned();
        let paths = [
            path("statev2.sqlite"),
            path("secrets"),
            path(&format!("secrets{}key", std::path::MAIN_SEPARATOR)),
            path("notes"),
            "~/userdata".to_string(),
            "userdata".to_string(),
            path("missing"),
        ];
        assert_eq!(
            get_metadata(&paths, &host),
            vec![
                None,
                None,
                None,
                Some(EntryMetadata::File {
                    byte_length: 8,
                    mime_type: Some("application/pdf"),
                }),
                Some(EntryMetadata::Directory),
                None,
                None,
            ]
        );
    }

    #[test]
    fn strips_verbatim_prefixes() {
        assert_eq!(strip_verbatim(r"\\?\C:\x"), r"C:\x");
        assert_eq!(strip_verbatim(r"\\?\UNC\srv\share"), r"\\srv\share");
        assert_eq!(strip_verbatim("/x"), "/x");
    }
}
