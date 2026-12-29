//! `filesystem.browse`, ported from `browse` and `resolveBrowseTarget` in
//! `apps/server/src/workspace/WorkspaceEntries.ts`: the child folders matching a
//! partly typed path. `None` means Node answers, which it does for every error;
//! `Some(Err(Unsortable))` that it answers because a name may sort unlike Node's collation.
//! `browse_alone` is for a server without Node.

use std::fs;
use std::io;

use ortres_paths::{expand_home_path, is_explicit_relative_path, is_windows_absolute_path};
use serde_json::{Map, Value};

use crate::metadata::{is_sep, namespaced_path};
use crate::read_file::{is_plain_root, resolve_absolute, root_length, separator};

pub use crate::collation::COLLATOR;
use crate::collation::{Unsortable, alone};

/// Why a path cannot be browsed.
#[derive(Debug)]
pub enum Unbrowsed {
    /// A Windows path on another platform.
    WindowsPath,
    /// A relative path without a project it starts at.
    NoProject,
    /// The folder that could not be read.
    Unread(String, io::Error),
}

pub fn browse_alone(partial_path: &str, cwd: Option<&str>, home: &str) -> Result<Value, Unbrowsed> {
    if !cfg!(windows) && is_windows_absolute_path(partial_path) {
        return Err(Unbrowsed::WindowsPath);
    }
    let path = if is_explicit_relative_path(partial_path) {
        let cwd = expand_home_path(cwd.ok_or(Unbrowsed::NoProject)?, home);
        format!("{cwd}{}{partial_path}", separator())
    } else {
        expand_home_path(partial_path, home)
    };
    let absolute = if is_plain_root(&path) {
        path
    } else {
        // From the folder this process runs in, as `path.resolve` does.
        let absolute = std::path::absolute(&path);
        let absolute = absolute.map_err(|error| Unbrowsed::Unread(path, error))?;
        absolute.to_string_lossy().into_owned()
    };
    let unread = |parent: &str, why: &str| {
        let error = io::Error::other(why.to_owned());
        Err(Unbrowsed::Unread(parent.to_owned(), error))
    };
    let target = Target::of(partial_path, resolve_absolute(&absolute));
    match target.list() {
        Ok(Some(Ok(answer))) => Ok(answer),
        Ok(Some(Err(Unsortable)) | None) => unread(&target.parent_path, "unsortable names"),
        Err(error) => Err(Unbrowsed::Unread(target.parent_path, error)),
    }
}

/// The answer for `partialPath`, resolved against `cwd` when it starts with `./` or `../`.
pub fn browse(
    partial_path: &str,
    cwd: Option<&str>,
    home: &str,
) -> Option<Result<Value, Unsortable>> {
    let resolved = resolve_target(partial_path, cwd, home)?;
    Target::of(partial_path, resolved).list().ok()?
}

/// The folder whose children are listed, and what their names start with.
struct Target {
    parent_path: String,
    prefix: String,
    show_hidden: bool,
}

impl Target {
    fn of(partial_path: &str, resolved: String) -> Self {
        let ends_with_separator = partial_path.ends_with(['/', '\\']) || partial_path == "~";
        let (parent_path, prefix) = if ends_with_separator {
            (resolved, String::new())
        } else {
            split_last(&resolved)
        };
        Self {
            show_hidden: ends_with_separator || prefix.starts_with('.'),
            parent_path,
            prefix,
        }
    }

    fn list(&self) -> io::Result<Option<Result<Value, Unsortable>>> {
        match fs::read_dir(namespaced_path(&self.parent_path)) {
            Ok(dirents) => Ok(self.children(dirents)),
            // Node lists nothing for EACCES and EPERM.
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                Ok(Some(Ok(result(&self.parent_path, Vec::new()))))
            }
            Err(error) => Err(error),
        }
    }

    fn children(&self, dirents: fs::ReadDir) -> Option<Result<Value, Unsortable>> {
        let Self {
            parent_path,
            prefix,
            show_hidden,
        } = self;
        let collator = COLLATOR.as_ref()?;
        let lower_prefix = prefix.to_lowercase();
        let mut entries = Vec::new();
        for dirent in dirents {
            let dirent = match dirent {
                Ok(dirent) => dirent,
                Err(_) if alone() => continue,
                Err(_) => return None,
            };
            let name = match dirent.file_name().into_string() {
                Ok(name) => name,
                // Node shows such a name but cannot open it.
                Err(_) if alone() => continue,
                Err(_) => return None,
            };
            if !name.to_lowercase().starts_with(&lower_prefix)
                || (!show_hidden && name.starts_with('.'))
            {
                continue;
            }
            let full_path = join(parent_path, &name);
            let kind = match dirent.file_type() {
                Ok(kind) => kind,
                Err(_) if alone() => continue,
                Err(_) => return None,
            };
            let is_folder = if kind.is_symlink() {
                fs::metadata(namespaced_path(&full_path)).is_ok_and(|target| target.is_dir())
            } else {
                kind.is_dir()
            };
            if is_folder {
                // The schema refuses edge whitespace, which ICU compares by rules not ported.
                if name.trim() != name {
                    if alone() {
                        continue;
                    }
                    return None;
                }
                if !crate::collation::sortable(&name) {
                    return Some(Err(Unsortable));
                }
                entries.push((name, full_path));
            }
        }
        entries.sort_by(|(left, _), (right, _)| collator.compare(left, right));
        Some(Ok(result(parent_path, entries)))
    }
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
    // `C:foo` and bare names resolve in ways not ported here.
    is_plain_root(&absolute).then(|| resolve_absolute(&absolute))
}

/// `path.dirname` and `path.basename` of a resolved path.
fn split_last(resolved: &str) -> (String, String) {
    let root = root_length(resolved);
    match resolved.rfind(is_sep) {
        Some(index) if resolved.len() > root => {
            // The parent keeps the root's separator: `C:\`, `\\server\share\`, `/`.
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

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn sorted(names: &[&str]) -> Vec<String> {
        let collator = COLLATOR.as_ref().expect("collator");
        let mut names: Vec<String> = names.iter().map(|name| (*name).to_string()).collect();
        names.sort_by(|left, right| collator.compare(left, right));
        names
    }

    #[test]
    fn sorts_like_node() {
        // Node 24, ICU 78.3, en-US.
        let node = [
            "_x",
            "~y",
            "$us",
            "€uro",
            "①",
            "1ab",
            "①ab",
            "3",
            "Å",
            "Ä",
            "a b",
            "a_b",
            "a-b",
            "a.b",
            "a1",
            "a10",
            "a2",
            "aeble",
            "Æble",
            "anh",
            "Anh",
            "Ánh",
            "ảnh",
            "da",
            "đa",
            "Đà Nẵng",
            "Dz",
            "ǅ",
            "eclair",
            "éclair",
            "Ecole",
            "École",
            "ﬀ",
            "file",
            "ﬁle",
            "İstanbul",
            "ı",
            "nu",
            "ñu",
            "o",
            "Ö",
            "ø",
            "ơ",
            "Ơ",
            "Œuvre",
            "ss",
            "ß",
            "straße",
            "tieng",
            "Tiêng",
            "Tiếng Việt",
            "u",
            "Ư",
            "Ừ",
            "x́",
            "xá",
            "Ⅻ",
            "ỹ",
            "Ỹ",
            "zeta",
            "Zeta",
            "ελλάδα",
            "Москва",
            "한국",
            "中文",
            "日本",
        ];
        let mut reversed = node;
        reversed.reverse();
        assert_eq!(sorted(&reversed), node);
        let node = [
            "a", "A", "a b", "a_b", "a-b", "a.b", "a1", "a10", "a2", "ab", "aB", "Ab", "b", "B",
        ];
        let mut reversed = node;
        reversed.reverse();
        assert_eq!(sorted(&reversed), node);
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
        for name in [
            "a",
            "B",
            "Alpha",
            "alpha-2",
            ".hidden",
            "deep/one",
            "cafe",
            "caf\u{e9}",
        ] {
            fs::create_dir_all(dir.path().join(name)).expect("dir");
        }
        fs::write(dir.path().join("file.txt"), "x").expect("file");
        let root = dir.path().to_string_lossy().to_string();
        let sep = separator();
        let names = |answer: Option<Result<Value, Unsortable>>| -> Vec<String> {
            answer.expect("answer").expect("sortable")["entries"]
                .as_array()
                .expect("entries")
                .iter()
                .map(|entry| entry["name"].as_str().expect("name").to_string())
                .collect()
        };
        assert_eq!(
            names(browse(&format!("{root}{sep}"), None, "")),
            [
                ".hidden",
                "a",
                "Alpha",
                "alpha-2",
                "B",
                "cafe",
                "caf\u{e9}",
                "deep"
            ]
        );
        assert_eq!(
            names(browse(&format!("{root}{sep}c"), None, "")),
            ["cafe", "caf\u{e9}"]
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
        let answer = browse(&format!("{root}{sep}a"), None, "")
            .expect("answer")
            .expect("sortable");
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

        let missing = format!("{root}{sep}missing{sep}");
        let Err(Unbrowsed::Unread(parent, error)) = browse_alone(&missing, None, "") else {
            unreachable!("a missing folder was listed");
        };
        assert_eq!(parent, format!("{root}{sep}missing"));
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(matches!(
            browse_alone("./a", None, ""),
            Err(Unbrowsed::NoProject)
        ));
        assert!(browse_alone(&format!("{root}{sep}"), None, "").is_ok());
    }
}
