//! `filesystem.browse`, ported from `browse` and `resolveBrowseTarget` in
//! `apps/server/src/workspace/WorkspaceEntries.ts`: the child folders matching a
//! partly typed path. `None` means Node answers, which it does for every error.

use std::cmp::Ordering;
use std::fs;
use std::io;

use ortres_paths::{expand_home_path, is_explicit_relative_path, is_windows_absolute_path};
use serde_json::{Map, Value};

use crate::metadata::{is_sep, namespaced_path};
use crate::read_file::{is_plain_root, resolve_absolute, separator};

/// The answer for `partialPath`, resolved against `cwd` when it starts with `./` or `../`.
pub fn browse(partial_path: &str, cwd: Option<&str>, home: &str) -> Option<Value> {
    let resolved = resolve_target(partial_path, cwd, home)?;
    let ends_with_separator = partial_path.ends_with(['/', '\\']) || partial_path == "~";
    let (parent_path, prefix) = if ends_with_separator {
        (resolved, String::new())
    } else {
        split_last(&resolved)
    };

    let dirents = match fs::read_dir(namespaced_path(&parent_path)) {
        Ok(dirents) => dirents,
        // Node lists nothing for EACCES and EPERM.
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            return Some(result(&parent_path, Vec::new()));
        }
        Err(_) => return None,
    };
    let show_hidden = ends_with_separator || prefix.starts_with('.');
    let lower_prefix = prefix.to_lowercase();
    let mut entries = Vec::new();
    for dirent in dirents {
        let dirent = dirent.ok()?;
        let name = dirent.file_name().into_string().ok()?;
        if !name.to_lowercase().starts_with(&lower_prefix)
            || (!show_hidden && name.starts_with('.'))
        {
            continue;
        }
        let full_path = join(&parent_path, &name);
        let kind = dirent.file_type().ok()?;
        let is_folder = if kind.is_symlink() {
            fs::metadata(namespaced_path(&full_path)).is_ok_and(|target| target.is_dir())
        } else {
            kind.is_dir()
        };
        if is_folder {
            // ICU orders other characters by rules not ported; the schema refuses edge whitespace.
            if !name.is_ascii() || name.trim() != name {
                return None;
            }
            entries.push((name, full_path));
        }
    }
    entries.sort_by(|(left, _), (right, _)| locale_compare(left, right));
    Some(result(&parent_path, entries))
}

fn resolve_target(partial_path: &str, cwd: Option<&str>, home: &str) -> Option<String> {
    // Node fails for a Windows path on another platform.
    if !cfg!(windows) && is_windows_absolute_path(partial_path) {
        return None;
    }
    let absolute = if is_explicit_relative_path(partial_path) {
        let cwd = expand_home_path(cwd?, home);
        if !is_plain_root(&cwd) {
            return None;
        }
        format!("{cwd}{}{partial_path}", separator())
    } else {
        expand_home_path(partial_path, home)
    };
    // `C:foo`, UNC shares and bare names resolve in ways not ported here.
    is_plain_root(&absolute).then(|| resolve_absolute(&absolute))
}

/// `path.dirname` and `path.basename` of a resolved path.
fn split_last(resolved: &str) -> (String, String) {
    let root = if cfg!(windows) { 3 } else { 1 };
    match resolved.rfind(is_sep) {
        Some(index) if resolved.len() > root => {
            // The parent keeps the root's separator: `C:\`, `/`.
            let parent = &resolved[..index.max(root)];
            (parent.to_string(), resolved[index + 1..].to_string())
        }
        _ => (resolved.to_string(), String::new()),
    }
}

fn join(parent: &str, name: &str) -> String {
    if parent.ends_with(is_sep) {
        format!("{parent}{name}")
    } else {
        format!("{parent}{}{name}", separator())
    }
}

fn result(parent_path: &str, entries: Vec<(String, String)>) -> Value {
    let entries = entries
        .into_iter()
        .map(|(name, full_path)| {
            let mut entry = Map::new();
            entry.insert("name".into(), Value::String(name));
            entry.insert("fullPath".into(), Value::String(full_path));
            Value::Object(entry)
        })
        .collect();
    let mut answer = Map::new();
    answer.insert("parentPath".into(), Value::String(parent_path.to_string()));
    answer.insert("entries".into(), Value::Array(entries));
    Value::Object(answer)
}

/// ICU's primary order for printable ASCII, letters lowercased, as Node's English
/// `localeCompare` sorts them.
const PRIMARY_ORDER: &str =
    " _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$0123456789abcdefghijklmnopqrstuvwxyz";

fn primary(c: char) -> usize {
    let lower = c.to_ascii_lowercase();
    PRIMARY_ORDER
        .find(lower)
        .unwrap_or(PRIMARY_ORDER.len() + usize::from(lower as u8))
}

/// `String.prototype.localeCompare` for ASCII names under an English locale:
/// characters first, then case at the first difference, lowercase first.
pub fn locale_compare(left: &str, right: &str) -> Ordering {
    left.chars()
        .map(primary)
        .cmp(right.chars().map(primary))
        .then_with(|| {
            left.chars()
                .zip(right.chars())
                .map(|(l, r)| r.is_ascii_lowercase().cmp(&l.is_ascii_lowercase()))
                .find(|order| order.is_ne())
                .unwrap_or(Ordering::Equal)
        })
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn sorted(names: &[&str]) -> Vec<String> {
        let mut names: Vec<String> = names.iter().map(|name| (*name).to_string()).collect();
        names.sort_by(|left, right| locale_compare(left, right));
        names
    }

    #[test]
    fn sorts_like_node() {
        // Node 24, ICU 78.3, en-US.
        let node = [
            "a", "A", "a b", "a_b", "a-b", "a.b", "a1", "a10", "a2", "ab", "aB", "Ab", "b", "B",
        ];
        let mut shuffled = node;
        shuffled.reverse();
        assert_eq!(sorted(&shuffled), node);
        let node = ["file", "fIle", "File", "FILE"];
        assert_eq!(sorted(&["FILE", "File", "file", "fIle"]), node);
    }

    #[test]
    fn splits_like_dirname_and_basename() {
        let split = |path: &str| split_last(path);
        if cfg!(windows) {
            assert_eq!(split(r"C:\a\b"), (r"C:\a".into(), "b".into()));
            assert_eq!(split(r"C:\a"), (r"C:\".into(), "a".into()));
            assert_eq!(split(r"C:\"), (r"C:\".into(), String::new()));
        } else {
            assert_eq!(split("/a/b"), ("/a".into(), "b".into()));
            assert_eq!(split("/a"), ("/".into(), "a".into()));
            assert_eq!(split("/"), ("/".into(), String::new()));
        }
    }

    #[test]
    fn lists_matching_folders() {
        let dir = tempfile::tempdir().expect("dir");
        for name in ["a", "B", "Alpha", "alpha-2", ".hidden", "deep/one"] {
            fs::create_dir_all(dir.path().join(name)).expect("dir");
        }
        fs::write(dir.path().join("file.txt"), "x").expect("file");
        let root = dir.path().to_string_lossy().to_string();
        let sep = separator();
        let names = |answer: Option<Value>| -> Vec<String> {
            answer.expect("answer")["entries"]
                .as_array()
                .expect("entries")
                .iter()
                .map(|entry| entry["name"].as_str().expect("name").to_string())
                .collect()
        };
        assert_eq!(
            names(browse(&format!("{root}{sep}"), None, "")),
            [".hidden", "a", "Alpha", "alpha-2", "B", "deep"]
        );
        assert_eq!(
            names(browse(&format!("{root}{sep}AL"), None, "")),
            ["Alpha", "alpha-2"]
        );
        assert_eq!(
            names(browse(&format!("{root}{sep}.h"), None, "")),
            [".hidden"]
        );
        assert_eq!(names(browse("./deep/", Some(&root), "")), ["one"]);
        let answer = browse(&format!("{root}{sep}a"), None, "").expect("answer");
        assert_eq!(answer["parentPath"], Value::String(root.clone()));
        assert_eq!(
            answer["entries"][0]["fullPath"],
            Value::String(format!("{root}{sep}a"))
        );
    }

    #[test]
    fn hands_errors_back() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path().to_string_lossy().to_string();
        let sep = separator();
        assert_eq!(browse(&format!("{root}{sep}missing{sep}"), None, ""), None);
        assert_eq!(browse("./a", None, ""), None);
        fs::create_dir(dir.path().join("caf\u{e9}")).expect("dir");
        assert_eq!(browse(&format!("{root}{sep}c"), None, ""), None);
    }
}
