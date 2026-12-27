//! Port of the `directoryPath` branch of `WorkspaceEntries.list`
//! (apps/server/src/workspace/WorkspaceEntries.ts) and the error mapping in ws.ts.

use ortres_shared::host_process::repaired_environment;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const IGNORE_CHECK_CHUNK_SIZE: usize = 1000;
const SEP: char = std::path::MAIN_SEPARATOR;

#[derive(Clone, Copy)]
enum Kind {
    File,
    Directory,
}

struct Entry {
    path: String,
    kind: Kind,
    ignored: bool,
}

/// `Ok(value)` is the success value; `Err(value)` is the encoded `ProjectListEntriesError`.
/// `git` is the command Node resolved (`AppState.git`). Node runs `git check-ignore` through
/// `VcsProcess` and treats any failure as "not ignored" (`Effect.orElseSucceed(() => undefined)`
/// in WorkspaceEntries.ts), so `None` labels nothing ignored, as Node does without git.
pub fn list(git: Option<&str>, cwd: &str, directory_path: &str) -> Result<Value, Value> {
    let normalized_cwd = resolve(&[&expand_home(cwd.trim())]);
    match std::fs::metadata(&normalized_cwd) {
        Err(_) => {
            return Err(entries_error(
                cwd,
                "workspace_root_not_found",
                &normalized_cwd,
                None,
                "WorkspaceRootNotExistsError",
                &format!("Workspace root does not exist: {normalized_cwd}"),
                None,
            ));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(entries_error(
                cwd,
                "workspace_root_not_directory",
                &normalized_cwd,
                None,
                "WorkspaceRootNotDirectoryError",
                &format!("Workspace root is not a directory: {normalized_cwd}"),
                None,
            ));
        }
        Ok(_) => {}
    }
    let read_error = |inner: Value| {
        let message = format!(
            "Failed to read workspace directory '{}' while browsing '{}' from '{}'.",
            resolve(&[&normalized_cwd, directory_path]),
            directory_path,
            normalized_cwd
        );
        entries_error(
            cwd,
            "directory_list_failed",
            &normalized_cwd,
            Some(&message),
            "WorkspaceEntriesReadDirectoryError",
            &message,
            Some(inner),
        )
    };
    let (absolute_path, relative_path) = if directory_path.is_empty() {
        (normalized_cwd.clone(), String::new())
    } else {
        resolve_within_root(&normalized_cwd, directory_path).ok_or_else(|| {
            read_error(cause(
                "WorkspacePathOutsideRootError",
                &format!(
                    "Workspace file path must be relative to the project root: {directory_path}"
                ),
            ))
        })?
    };
    let listed =
        read_directory(&normalized_cwd, &absolute_path, &relative_path).map_err(read_error)?;
    let Listed {
        mut entries,
        through_symlink,
        nested_git_roots,
    } = listed;

    let mut git_root = String::new();
    let mut git_prefix = String::new();
    for nested in &nested_git_roots {
        let probe = format!("{nested}/.git");
        if check_ignore(
            git,
            &normalized_cwd,
            &git_root,
            &git_prefix,
            &[probe.as_str()],
        )
        .map(|r| r.code)
            != Some(128)
        {
            continue;
        }
        git_root = nested.clone();
        git_prefix = format!("{git_root}/");
    }
    let directory_git_path = relative_path.get(git_prefix.len()..).unwrap_or("");
    if entries.len() > IGNORE_CHECK_CHUNK_SIZE
        && !directory_git_path.is_empty()
        && !through_symlink
        && !directory_git_path.contains(['*', '?', '[', '\\'])
        && check_ignore(
            git,
            &normalized_cwd,
            &git_root,
            &git_prefix,
            &[relative_path.as_str()],
        )
        .map(|r| r.code)
            == Some(0)
    {
        for entry in &mut entries {
            entry.ignored = true;
        }
        return Ok(success(&entries));
    }
    let mut ignored = HashSet::new();
    for chunk in entries.chunks(IGNORE_CHECK_CHUNK_SIZE) {
        let paths: Vec<&str> = chunk.iter().map(|e| e.path.as_str()).collect();
        let Some(result) = check_ignore(git, &normalized_cwd, &git_root, &git_prefix, &paths)
        else {
            break;
        };
        if result.code != 0 && result.code != 1 {
            break;
        }
        for path in result.stdout.split('\0') {
            ignored.insert(format!(
                "{git_prefix}{}",
                path.strip_prefix("./").unwrap_or(path)
            ));
        }
    }
    for entry in &mut entries {
        entry.ignored = ignored.contains(&entry.path);
    }
    Ok(success(&entries))
}

fn success(entries: &[Entry]) -> Value {
    let entries: Vec<Value> = entries
        .iter()
        .map(|entry| {
            let mut object = Map::new();
            object.insert("path".into(), Value::String(entry.path.clone()));
            let kind = match entry.kind {
                Kind::File => "file",
                Kind::Directory => "directory",
            };
            object.insert("kind".into(), Value::String(kind.into()));
            if entry.ignored {
                object.insert("ignored".into(), Value::Bool(true));
            }
            Value::Object(object)
        })
        .collect();
    json!({ "entries": entries, "truncated": false })
}

fn entries_error(
    cwd: &str,
    failure: &str,
    normalized_cwd: &str,
    detail: Option<&str>,
    cause_name: &str,
    cause_message: &str,
    inner: Option<Value>,
) -> Value {
    let mut object = Map::new();
    object.insert("_tag".into(), json!("ProjectListEntriesError"));
    object.insert("cwd".into(), json!(cwd));
    object.insert("failure".into(), json!(failure));
    object.insert("normalizedCwd".into(), json!(normalized_cwd));
    if let Some(detail) = detail {
        object.insert("detail".into(), json!(detail));
    }
    object.insert(
        "message".into(),
        json!(format!("Failed to list workspace entries in '{cwd}'.")),
    );
    let mut outer = cause(cause_name, cause_message);
    if let (Some(inner), Value::Object(fields)) = (inner, &mut outer) {
        fields.insert("cause".into(), inner);
    }
    object.insert("cause".into(), outer);
    Value::Object(object)
}

/// effect's `Schema.Defect` encodes an `Error` as `{ name, message, cause? }`.
fn cause(name: &str, message: &str) -> Value {
    json!({ "name": name, "message": message })
}

/// Node puts libuv's errno text in the message, e.g. `ENOENT: no such file or directory, realpath '<path>'`.
pub(crate) fn node_fs_error(error: &std::io::Error, syscall: &str, path: &str) -> Value {
    use std::io::ErrorKind;
    let errno = match error.kind() {
        ErrorKind::NotFound => "ENOENT: no such file or directory",
        ErrorKind::NotADirectory => "ENOTDIR: not a directory",
        // EACCES has the same number on every Unix; Windows answers EPERM.
        ErrorKind::PermissionDenied if cfg!(unix) && error.raw_os_error() == Some(13) => {
            "EACCES: permission denied"
        }
        ErrorKind::PermissionDenied => "EPERM: operation not permitted",
        ErrorKind::InvalidFilename => "ENAMETOOLONG: name too long",
        _ => return cause("Error", &format!("{error}, {syscall} '{path}'")),
    };
    cause("Error", &format!("{errno}, {syscall} '{path}'"))
}

struct Listed {
    entries: Vec<Entry>,
    through_symlink: bool,
    nested_git_roots: Vec<String>,
}

fn read_directory(
    normalized_cwd: &str,
    absolute: &str,
    relative_path: &str,
) -> Result<Listed, Value> {
    let root =
        realpath(normalized_cwd).map_err(|e| node_fs_error(&e, "realpath", normalized_cwd))?;
    let directory = realpath(absolute).map_err(|e| node_fs_error(&e, "realpath", absolute))?;
    let relative = relative_path_of(&root, &directory);
    if relative == ".."
        || relative.starts_with(&format!("..{SEP}"))
        || is_absolute(&relative)
        || relative.split(SEP).any(|s| s == ".git")
        || relative_path.split('/').any(|s| s == ".git")
    {
        return Err(cause(
            "Error",
            "Directory must be inside the workspace and outside .git.",
        ));
    }
    let mut visited: Option<Vec<String>> = None;
    let mut entries = Vec::new();
    let scandir = |e: std::io::Error| node_fs_error(&e, "scandir", &directory);
    for child in std::fs::read_dir(&directory).map_err(scandir)? {
        let child = child.map_err(scandir)?;
        let name = child.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let file_type = child.file_type().map_err(scandir)?;
        let kind = if file_type.is_symlink() {
            symlink_kind(
                &root,
                normalized_cwd,
                relative_path,
                &directory,
                &name,
                &mut visited,
            )
        } else if file_type.is_dir() {
            Some(Kind::Directory)
        } else if file_type.is_file() {
            Some(Kind::File)
        } else {
            None
        };
        if let Some(kind) = kind {
            let path = if relative_path.is_empty() {
                name
            } else {
                format!("{relative_path}/{name}")
            };
            entries.push(Entry {
                path,
                kind,
                ignored: false,
            });
        }
    }
    let segments: Vec<&str> = relative_path.split('/').filter(|s| !s.is_empty()).collect();
    let mut nested_git_roots = Vec::new();
    for index in 1..=segments.len() {
        let candidate = segments[..index].join("/");
        let dot_git = Path::new(normalized_cwd).join(&candidate).join(".git");
        if std::fs::symlink_metadata(dot_git).is_ok() {
            nested_git_roots.push(candidate);
        }
    }
    let through_symlink = relative != relative_path.replace('/', &SEP.to_string());
    Ok(Listed {
        entries,
        through_symlink,
        nested_git_roots,
    })
}

fn symlink_kind(
    root: &str,
    normalized_cwd: &str,
    relative_path: &str,
    directory: &str,
    name: &str,
    visited: &mut Option<Vec<String>>,
) -> Option<Kind> {
    let resolved = realpath(&Path::new(directory).join(name).to_string_lossy()).ok()?;
    if !is_same_or_inside(root, &resolved)
        || relative_path_of(root, &resolved)
            .split(SEP)
            .any(|s| s == ".git")
    {
        return None;
    }
    let meta = std::fs::metadata(&resolved).ok()?;
    if meta.is_file() {
        return Some(Kind::File);
    }
    if !meta.is_dir() {
        return None;
    }
    if visited.is_none() {
        let mut folders = vec![root.to_string()];
        let mut current = PathBuf::from(normalized_cwd);
        for segment in relative_path.split('/').filter(|s| !s.is_empty()) {
            current.push(segment);
            folders.push(realpath(&current.to_string_lossy()).ok()?);
        }
        *visited = Some(folders);
    }
    let cycles = visited
        .as_ref()
        .is_some_and(|folders| folders.iter().any(|f| is_same_or_inside(&resolved, f)));
    (!cycles).then_some(Kind::Directory)
}

struct GitResult {
    code: i32,
    stdout: String,
}

fn check_ignore(
    git: Option<&str>,
    normalized_cwd: &str,
    git_root: &str,
    git_prefix: &str,
    paths: &[&str],
) -> Option<GitResult> {
    let mut stdin = String::new();
    for path in paths {
        stdin.push_str("./");
        stdin.push_str(path.get(git_prefix.len()..).unwrap_or(""));
        stdin.push('\0');
    }
    let mut command = Command::new(git?);
    command
        .envs(repaired_environment().variables())
        .args([
            "-c",
            "core.fsmonitor=false",
            "check-ignore",
            "-z",
            "--stdin",
        ])
        .current_dir(resolve(&[normalized_cwd, git_root]))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW would still start a hidden conhost.exe (~6 MB) per git call.
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        command.creation_flags(DETACHED_PROCESS);
    }
    let mut child = command.spawn().ok()?;
    let mut pipe = child.stdin.take()?;
    let writer = std::thread::spawn(move || pipe.write_all(stdin.as_bytes()));
    let output = child.wait_with_output().ok()?;
    writer.join().ok()?.ok()?;
    Some(GitResult {
        code: output.status.code()?,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
    })
}

// ---- Node `path` semantics for the host platform ----

fn expand_home(input: &str) -> String {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default();
    if input == "~" {
        return home;
    }
    match input
        .strip_prefix("~/")
        .or_else(|| input.strip_prefix("~\\"))
    {
        Some(rest) => format!("{home}{SEP}{rest}"),
        None => input.to_string(),
    }
}

pub(crate) fn is_absolute(path: &str) -> bool {
    if cfg!(windows) {
        let bytes = path.as_bytes();
        path.starts_with(['/', '\\'])
            || (bytes.len() >= 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && (bytes[2] == b'/' || bytes[2] == b'\\'))
    } else {
        path.starts_with('/')
    }
}

/// `path.resolve(...parts)`: absolute, normalized, no trailing separator.
pub(crate) fn resolve(parts: &[&str]) -> String {
    crate::workspace_paths::path_resolve(parts)
}

fn components(path: &str) -> Vec<&str> {
    path.split(SEP).filter(|s| !s.is_empty()).collect()
}

fn same_component(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

/// `path.relative(from, to)` for two absolute, resolved paths.
pub(crate) fn relative_path_of(from: &str, to: &str) -> String {
    let from = components(from);
    let to_parts = components(to);
    let common = from
        .iter()
        .zip(&to_parts)
        .take_while(|(a, b)| same_component(a, b))
        .count();
    if cfg!(windows) && common == 0 && !from.is_empty() {
        return to.to_string();
    }
    let mut parts: Vec<&str> = vec![".."; from.len() - common];
    parts.extend_from_slice(&to_parts[common..]);
    parts.join(&SEP.to_string())
}

fn is_same_or_inside(parent: &str, child: &str) -> bool {
    let relative = relative_path_of(parent, child);
    relative != ".." && !relative.starts_with(&format!("..{SEP}")) && !is_absolute(&relative)
}

fn resolve_within_root(root: &str, relative_path: &str) -> Option<(String, String)> {
    if is_absolute(relative_path) {
        return None;
    }
    let absolute = resolve(&[root, relative_path]);
    let relative = relative_path_of(root, &absolute).replace(SEP, "/");
    if relative.is_empty()
        || relative == "."
        || relative.starts_with("../")
        || relative == ".."
        || is_absolute(&relative)
    {
        return None;
    }
    Some((absolute, relative))
}

fn realpath(path: &str) -> std::io::Result<String> {
    let canonical = std::fs::canonicalize(path)?;
    let text = canonical.to_string_lossy();
    Ok(match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_string(),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_path_that_climbs_out_of_the_root_is_refused_before_it_is_read() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().to_str().unwrap();
        assert_eq!(resolve_within_root(root, "a/../../outside"), None);
        assert_eq!(resolve_within_root(root, "missing/../.."), None);
        let (absolute, relative) = resolve_within_root(root, "a/../b").unwrap();
        assert_eq!(relative, "b");
        assert_eq!(absolute, format!("{root}{SEP}b"));
    }

    /// Node runs the git it resolved; when that fails (or there is none), `checkIgnore` succeeds
    /// with `undefined` and nothing is labelled ignored.
    #[test]
    fn check_ignore_runs_the_git_it_is_given_and_labels_nothing_without_it() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(root.path().join("ignored.txt"), "").unwrap();
        std::fs::write(root.path().join("kept.txt"), "").unwrap();
        let cwd = root.path().to_str().unwrap();
        let missing = root.path().join("no-such-git");
        for git in [None, Some(missing.to_str().unwrap())] {
            let listed = list(git, cwd, "").unwrap();
            let entries = listed["entries"].as_array().unwrap();
            assert_eq!(entries.len(), 3);
            assert!(entries.iter().all(|entry| entry.get("ignored").is_none()));
        }
        assert!(check_ignore(None, cwd, "", "", &["ignored.txt"]).is_none());
        assert!(
            check_ignore(
                Some(missing.to_str().unwrap()),
                cwd,
                "",
                "",
                &["ignored.txt"]
            )
            .is_none()
        );
    }
}
