//! `orchestration.getWorkflowScript`, ported from `readWorkflowScript` and
//! `readContainedWorkflowFile` in `apps/server/src/orchestration-v2/`: a `.js`
//! file under `~/.claude/projects`, read up to 256 KiB. `None` means Node
//! answers, which it does for every error; without Node `read` says what failed.

use std::fs::{self, File};
use std::io::{self, Read};

use serde_json::{Value, json};

use crate::collation::alone;
use crate::metadata::{is_sep, namespaced_path};
use crate::read_file::{is_local_root, is_plain_root, node_realpath, resolve_absolute, separator};

const BYTE_CAP: u64 = 256 * 1024;
const EXTENSION: &str = ".js";

/// Why a script was not read: a `reason` of `OrchestrationGetWorkflowScriptError`, and the path
/// it is about.
#[derive(Debug, PartialEq, Eq)]
pub struct Unread {
    pub reason: &'static str,
    pub path: String,
}

/// The `{ scriptPath, contents, truncated }` answer for `script_path`.
pub fn read_workflow_script(script_path: &str, home: &str) -> Option<Value> {
    read(script_path, home).ok()
}

pub fn read(script_path: &str, home: &str) -> Result<Value, Unread> {
    let because = |reason: &'static str, path: &str| Unread {
        reason,
        path: path.to_owned(),
    };
    // A share is only asked for a script when the scripts are on one.
    let is_root = is_local_root(script_path) || (is_plain_root(home) && !is_local_root(home));
    if !is_root || !is_plain_root(script_path) || !has_js_extension(script_path) {
        return Err(because("invalid-path", script_path));
    }
    let sep = separator();
    let root = format!("{home}{sep}.claude{sep}projects");
    let root = node_realpath(&resolve_absolute(&root))
        .map_err(|_| because("root-unavailable", script_path))?;
    let resolved = node_realpath(script_path).map_err(|_| because("not-found", script_path))?;
    // Node compares the two strings exactly, case included.
    if !resolved.starts_with(&format!("{root}{sep}")) {
        return Err(because("outside-root", &resolved));
    }
    if !has_js_extension(&resolved) {
        return Err(because("not-js", &resolved));
    }
    let failed = |_: io::Error| because("read-failed", &resolved);
    let edge = |c: char| c.is_whitespace() || c == '\u{feff}';
    if !alone() && (resolved.starts_with(edge) || resolved.ends_with(edge)) {
        return Err(because("read-failed", &resolved));
    }
    let fs_path = namespaced_path(&resolved);
    // Checked before opening: a FIFO would block the open itself.
    if !fs::symlink_metadata(&fs_path).map_err(failed)?.is_file() {
        return Err(because("not-regular-file", &resolved));
    }
    let file = open_leaf(&fs_path).map_err(failed)?;
    let stat = file.metadata().map_err(failed)?;
    if !stat.is_file() {
        return Err(because("not-regular-file", &resolved));
    }
    if same_leaf(&stat, &fs_path) != Some(true) {
        return Err(because("changed-during-read", &resolved));
    }
    let size = stat.len();
    let mut bytes = Vec::new();
    file.take(size.min(BYTE_CAP))
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    let contents = match String::from_utf8(bytes) {
        Ok(contents) => contents,
        // The cap can cut a character too.
        Err(error) if alone() => String::from_utf8_lossy(error.as_bytes()).into_owned(),
        // Node decodes lossily; only text that needs no replacement is ported.
        Err(_) => return Err(because("read-failed", &resolved)),
    };
    Ok(json!({
        "scriptPath": resolved,
        "contents": contents,
        "truncated": size > BYTE_CAP,
    }))
}

/// `path.extname(path) === ".js"`, for a path without a trailing separator.
fn has_js_extension(path: &str) -> bool {
    let name = path.rsplit(is_sep).next().unwrap_or(path);
    name.len() > EXTENSION.len()
        && name.ends_with(EXTENSION)
        && !name[..name.len() - EXTENSION.len()]
            .chars()
            .all(|c| c == '.')
}

/// Opens the leaf itself, never through a link, so a swapped leaf is caught below.
#[cfg(windows)]
fn open_leaf(path: &std::path::Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(not(windows))]
fn open_leaf(path: &std::path::Path) -> io::Result<File> {
    File::open(path)
}

/// Node's inode check: the opened file is still the one the path names.
#[cfg(windows)]
fn same_leaf(stat: &fs::Metadata, _path: &std::path::Path) -> Option<bool> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    Some(stat.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
}

#[cfg(unix)]
fn same_leaf(stat: &fs::Metadata, path: &std::path::Path) -> Option<bool> {
    use std::os::unix::fs::MetadataExt;
    let leaf = fs::symlink_metadata(path).ok()?;
    Some(stat.ino() == leaf.ino() && stat.dev() == leaf.dev())
}

#[cfg(not(any(windows, unix)))]
fn same_leaf(_stat: &fs::Metadata, _path: &std::path::Path) -> Option<bool> {
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    struct Home {
        dir: tempfile::TempDir,
        home: String,
        projects: String,
    }

    fn home() -> Home {
        let dir = tempfile::tempdir().expect("dir");
        let home = node_realpath(&dir.path().to_string_lossy()).expect("home");
        let sep = separator();
        let projects = format!("{home}{sep}.claude{sep}projects");
        fs::create_dir_all(&projects).expect("projects");
        Home {
            dir,
            home,
            projects,
        }
    }

    #[test]
    fn reads_scripts_under_projects() {
        let h = home();
        let sep = separator();
        let path = format!("{}{sep}p{sep}flow.js", h.projects);
        fs::create_dir_all(format!("{}{sep}p", h.projects)).expect("dir");
        fs::write(&path, "export default 1;\n").expect("file");
        assert_eq!(
            read_workflow_script(&path, &h.home),
            Some(
                json!({ "scriptPath": path, "contents": "export default 1;\n", "truncated": false })
            )
        );
        let _ = &h.dir;
    }

    #[test]
    fn truncates_at_the_cap() {
        let h = home();
        let path = format!("{}{}big.js", h.projects, separator());
        let size = usize::try_from(BYTE_CAP).expect("cap") + 10;
        fs::write(&path, "a".repeat(size)).expect("file");
        let answer = read_workflow_script(&path, &h.home).expect("answer");
        assert_eq!(answer["truncated"], json!(true));
        assert_eq!(answer["contents"].as_str().map(str::len), Some(size - 10));
    }

    #[test]
    fn hands_the_rest_back() {
        let h = home();
        let sep = separator();
        let outside = format!("{}{sep}outside.js", h.home);
        fs::write(&outside, "x").expect("file");
        let text = format!("{}{sep}notes.txt", h.projects);
        fs::write(&text, "x").expect("file");
        let binary = format!("{}{sep}bad.js", h.projects);
        fs::write(&binary, [0xffu8, 0xfe]).expect("file");
        fs::create_dir(format!("{}{sep}dir.js", h.projects)).expect("dir");
        for (path, reason) in [
            (outside, "outside-root"),
            (text, "invalid-path"),
            (binary, "read-failed"),
            (format!("{}{sep}dir.js", h.projects), "not-regular-file"),
            (format!("{}{sep}missing.js", h.projects), "not-found"),
            (format!("{}{sep}.js", h.projects), "invalid-path"),
            ("relative/flow.js".to_string(), "invalid-path"),
        ] {
            assert_eq!(read_workflow_script(&path, &h.home), None, "{path}");
            let unread = read(&path, &h.home).expect_err("refused");
            assert_eq!(unread, Unread { reason, path });
        }
        let empty = home();
        fs::remove_dir(&empty.projects).expect("remove");
        assert_eq!(
            read_workflow_script(&format!("{}{sep}a.js", empty.projects), &empty.home),
            None
        );
    }

    #[test]
    fn hands_back_links_out_of_projects() {
        let h = home();
        let sep = separator();
        let outside = format!("{}{sep}secret.js", h.home);
        fs::write(&outside, "x").expect("file");
        let link = format!("{}{sep}link.js", h.projects);
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&outside, &link).is_ok();
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&outside, &link).is_ok();
        if made {
            assert_eq!(read_workflow_script(&link, &h.home), None);
        }
    }

    #[test]
    fn matches_node_extname() {
        assert!(has_js_extension("/a/flow.js"));
        assert!(has_js_extension("/a/.x.js"));
        assert!(!has_js_extension("/a/.js"));
        assert!(!has_js_extension("/a/..js"));
        assert!(!has_js_extension("/a/flow.JS"));
        assert!(!has_js_extension("/a/flow.js/"));
        assert!(!has_js_extension("/a/flow.mjs"));
    }
}
