//! `workspace.listFolders`, ported from `list` in `apps/server/src/workspace/WorkspaceFolders.ts`
//! with the `discoverFolders` scan it runs. Anything Node would fail on, or that this cannot be
//! sure reads the same, is `None`: the request goes to Node.

use crate::methods::is_untrimmed;
use crate::task_folder::{ProjectRow, project_file, project_row};
use ortres_fs::metadata::{is_within_root, namespaced_path};
use ortres_fs::read_file::{is_plain_root, node_realpath, resolve_absolute, separator};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io;

/// `PROJECT_TRACKED_FOLDERS_MAX` in packages/contracts/src/project.ts.
const TRACKED_FOLDERS_MAX: usize = 128;
/// What `ProjectTrackedFolder.name` allows.
const FOLDER_NAME_MAX: usize = 128;

/// The project row `readProject` would decode, or `None` for Node to answer.
pub fn read_project(connection: &Connection, project_id: &str) -> Option<ProjectRow> {
    project_row(connection, project_id)
}

/// `{ folders }` for a project read by [`read_project`].
pub fn answer(project: &ProjectRow) -> Option<Value> {
    let discovered = discover(&project.workspace_root)?;
    let folders = merge(discovered, &project.tracked_folders)?
        .into_iter()
        .map(classify)
        .collect::<Option<Vec<_>>>()?;
    Some(json!({ "folders": folders.into_iter().flatten().collect::<Vec<_>>() }))
}

struct Folder {
    path: String,
    name: String,
    discovered: Option<bool>,
}

fn join(base: &str, name: &str) -> String {
    if base.ends_with(['/', '\\']) {
        format!("{base}{name}")
    } else {
        format!("{base}{}{name}", separator())
    }
}

/// `fs.exists`: whether the entry itself is there, a dangling link included. Only a missing
/// entry is `false`; a failure Node may not share goes to Node.
fn exists(path: &str) -> Option<bool> {
    match std::fs::symlink_metadata(namespaced_path(path)) {
        Ok(_) => Some(true),
        Err(error) => missing(&error).then_some(false),
    }
}

/// `ownsHistory`: `.git` is a directory, through links.
fn owns_history(folder: &str) -> Option<bool> {
    match std::fs::metadata(namespaced_path(&join(folder, ".git"))) {
        Ok(info) => Some(info.is_dir()),
        Err(error) => missing(&error).then_some(false),
    }
}

fn missing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// `fileSystem.realPath`, falling back to the path itself as Node does.
fn real_path(path: &str) -> String {
    node_realpath(path).unwrap_or_else(|_| path.to_string())
}

/// `readDirectory` sorted by UTF-16 code units, as `toSorted()` does. `Some(None)` is a folder
/// that is not there.
fn read_names(folder: &str) -> Option<Option<Vec<String>>> {
    let entries = match std::fs::read_dir(namespaced_path(folder)) {
        Ok(entries) => entries,
        Err(error) => return missing(&error).then_some(None),
    };
    let mut names = entries
        .map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect::<Option<Vec<_>>>()?;
    names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    Some(Some(names))
}

fn visible(name: &str) -> bool {
    !name.starts_with('.') && name != "node_modules"
}

/// `boundedName` for a name it leaves as is; any other goes to Node.
fn bounded_name(name: &str) -> Option<String> {
    (!name.is_empty() && is_untrimmed(name) && name.encode_utf16().count() <= FOLDER_NAME_MAX)
        .then(|| name.to_string())
}

/// JavaScript's `\s`.
pub(crate) fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `parseGitmodulesPaths`. A line break the `/\r?\n/` split leaves inside a line goes to Node.
pub(crate) fn gitmodules_paths(text: &str) -> Option<Vec<String>> {
    if text.contains(['\u{2028}', '\u{2029}']) || text.replace("\r\n", "\n").contains('\r') {
        return None;
    }
    Some(
        text.split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .filter_map(|line| {
                let rest = line.trim_start_matches(is_js_space).strip_prefix("path")?;
                let value = rest
                    .trim_start_matches(is_js_space)
                    .strip_prefix('=')?
                    .trim_matches(is_js_space);
                let normalized = value.replace('"', "").replace('\\', "/");
                let normalized = normalized.trim_end_matches('/');
                (!normalized.is_empty()).then(|| normalized.to_string())
            })
            .collect(),
    )
}

/// A file read as `readFileString` decodes it; missing is empty.
fn read_text(path: &str) -> Option<String> {
    match std::fs::read(namespaced_path(path)) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes).ok()?;
            Some(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
        }
        Err(error) if missing(&error) => Some(String::new()),
        Err(_) => None,
    }
}

/// `path.resolve(root, entry)` for the entries this resolves exactly.
fn resolve_in(root: &str, entry: &str) -> Option<String> {
    if is_plain_root(entry) {
        return Some(resolve_absolute(entry));
    }
    if (cfg!(windows) && entry.contains(':')) || entry.starts_with(['/', '\\']) {
        return None;
    }
    Some(resolve_absolute(&join(root, entry)))
}

/// `discoverFolders`: the repositories a scan finds inside the project, less the ignored ones.
fn discover(workspace_root: &str) -> Option<Vec<Folder>> {
    if !is_plain_root(workspace_root) {
        return None;
    }
    let root = resolve_absolute(workspace_root);
    let ignored = match std::fs::read(namespaced_path(&join(&root, "t3.json"))) {
        Ok(contents) => match project_file(&contents)?.get("ignoreRepositories") {
            None => Vec::new(),
            Some(entries) => entries
                .as_array()?
                .iter()
                .map(|entry| resolve_in(&root, entry.as_str()?))
                .collect::<Option<Vec<_>>>()?,
        },
        Err(error) if missing(&error) => Vec::new(),
        Err(_) => return None,
    };
    if ignored.iter().any(|entry| is_within_root(&root, entry)) {
        return Some(Vec::new());
    }
    let Some(found) = scan(&root)? else {
        return Some(Vec::new());
    };
    let real_root = real_path(&root);
    let mut inside = Vec::new();
    for folder in found {
        if ignored
            .iter()
            .any(|entry| is_within_root(&folder.path, entry))
        {
            continue;
        }
        let real = real_path(&folder.path);
        if owns_history(&folder.path)? && real != real_root && is_within_root(&real, &real_root) {
            inside.push(Folder {
                discovered: Some(true),
                ..folder
            });
        }
    }
    Some(inside)
}

/// The Git folders `scanFolders` finds under `root`, uncapped. `Some(None)` is a root it
/// cannot read, which `discoverFolders` takes as none.
fn scan(root: &str) -> Option<Option<Vec<Folder>>> {
    let Some(names) = read_names(root)? else {
        return Some(None);
    };
    // A workspace file adds folders from lenient JSON, which is not ported.
    if names.iter().any(|name| name.ends_with(".code-workspace")) {
        return None;
    }
    let mut children = Vec::new();
    for name in names.iter().filter(|name| visible(name)) {
        let folder = join(root, name);
        if owns_history(&folder)? {
            children.push(Folder {
                name: bounded_name(name)?,
                path: folder,
                discovered: None,
            });
            continue;
        }
        if exists(&join(&folder, ".git"))? {
            continue;
        }
        let Some(nested) = read_names(&folder)? else {
            continue;
        };
        for nested_name in nested.iter().filter(|name| visible(name)) {
            let nested_path = join(&folder, nested_name);
            if owns_history(&nested_path)? {
                children.push(Folder {
                    name: bounded_name(nested_name)?,
                    path: nested_path,
                    discovered: None,
                });
            }
        }
    }
    let submodules: HashSet<String> = gitmodules_paths(&read_text(&join(root, ".gitmodules"))?)?
        .into_iter()
        .collect();
    let real_root = real_path(root);
    let prefix = join(root, "");
    let mut seen = HashSet::new();
    let mut folders = Vec::new();
    for folder in children {
        let real = real_path(&folder.path);
        if seen.contains(&real) || is_within_root(&real_root, &real) {
            continue;
        }
        seen.insert(real);
        let relative = folder.path.strip_prefix(&prefix)?.replace('\\', "/");
        if submodules.contains(&relative) {
            continue;
        }
        // `classify`: only Git folders are kept by `discoverFolders`.
        if exists(&join(&folder.path, ".git"))? {
            folders.push(folder);
        }
    }
    Some(Some(folders))
}

/// `mergeProjectFolders` with the stored folders, which `project_row` has validated.
fn merge(discovered: Vec<Folder>, tracked: &[Value]) -> Option<Vec<Folder>> {
    let found: HashSet<&str> = discovered
        .iter()
        .map(|folder| folder.path.as_str())
        .collect();
    let mut added = Vec::new();
    for folder in tracked {
        let discovered = match folder.get("discovered") {
            None => None,
            Some(value) => Some(value.as_bool()?),
        };
        let path = folder.get("path")?.as_str()?;
        if discovered != Some(true) && !found.contains(path) {
            added.push(Folder {
                path: path.to_string(),
                name: folder.get("name")?.as_str()?.to_string(),
                discovered,
            });
        }
    }
    added.truncate(TRACKED_FOLDERS_MAX);
    let mut merged = discovered;
    merged.truncate(TRACKED_FOLDERS_MAX - added.len());
    merged.extend(added);
    Some(merged)
}

/// `classify`, in the key order Node's `WorkspaceFolder` encoding writes.
fn classify(folder: Folder) -> Option<Option<Value>> {
    if !is_plain_root(&folder.path) {
        return None;
    }
    let state = if exists(&resolve_absolute(&join(&folder.path, ".git")))? {
        "git"
    } else if exists(&folder.path)? {
        "plain"
    } else {
        "missing"
    };
    let mut value = json!({ "name": folder.name, "path": folder.path, "state": state });
    if let Some(discovered) = folder.discovered {
        value["discovered"] = json!(discovered);
    }
    Some(Some(value))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::fs;

    fn real_dir() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("dir");
        let root = node_realpath(&dir.path().to_string_lossy()).expect("root");
        (dir, root)
    }

    fn repo(path: &str) {
        fs::create_dir_all(join(path, ".git")).expect("repo");
    }

    fn project(root: &str, tracked: Value) -> ProjectRow {
        ProjectRow {
            workspace_root: root.to_string(),
            tracked_folders: tracked.as_array().expect("array").clone(),
        }
    }

    #[test]
    fn finds_repositories_then_added_folders() {
        let (_dir, root) = real_dir();
        repo(&root);
        for name in [
            "b",
            "A",
            "node_modules/x",
            ".hidden",
            "src/z",
            "src/y",
            "src/.h",
        ] {
            repo(&join(&root, name));
        }
        fs::create_dir_all(join(&root, "plain/deeper")).expect("dir");
        // A linked worktree keeps `.git` as a file.
        fs::create_dir_all(join(&root, "wt")).expect("dir");
        fs::write(join(&root, "wt/.git"), "gitdir: x").expect("file");
        fs::write(join(&root, "file.txt"), "x").expect("file");
        let (_other, elsewhere) = real_dir();
        let tracked = json!([
            { "path": elsewhere, "name": "Else" },
            { "path": join(&root, "b"), "name": "dup", "discovered": false },
            { "path": join(&root, "old"), "name": "old", "discovered": true },
            { "path": join(&elsewhere, "gone"), "name": "Gone", "discovered": false },
        ]);
        let answer = answer(&project(&root, tracked)).expect("answer");
        let folder = |name: &str, path: String, state: &str| json!({ "name": name, "path": path, "state": state, "discovered": true });
        assert_eq!(
            answer,
            json!({ "folders": [
                folder("A", join(&root, "A"), "git"),
                folder("b", join(&root, "b"), "git"),
                folder("y", join(&join(&root, "src"), "y"), "git"),
                folder("z", join(&join(&root, "src"), "z"), "git"),
                { "name": "Else", "path": elsewhere, "state": "plain" },
                { "name": "Gone", "path": join(&elsewhere, "gone"), "state": "missing", "discovered": false },
            ]})
        );
        assert_eq!(
            answer["folders"][0].to_string(),
            format!(
                r#"{{"name":"A","path":{},"state":"git","discovered":true}}"#,
                json!(join(&root, "A"))
            )
        );
    }

    #[test]
    fn leaves_out_ignored_and_submodule_repositories() {
        let (_dir, root) = real_dir();
        for name in ["a", "b", "c/d"] {
            repo(&join(&root, name));
        }
        fs::write(
            join(&root, ".gitmodules"),
            "[submodule \"b\"]\n\tpath = \"b/\"\r\n",
        )
        .expect("file");
        fs::write(join(&root, "t3.json"), r#"{"ignoreRepositories":["c"]}"#).expect("file");
        let found = answer(&project(&root, json!([]))).expect("answer");
        assert_eq!(found["folders"].as_array().map(Vec::len), Some(1));
        assert_eq!(found["folders"][0]["name"], json!("a"));
        fs::write(join(&root, "t3.json"), r#"{"ignoreRepositories":["."]}"#).expect("file");
        assert_eq!(
            answer(&project(&root, json!([]))),
            Some(json!({ "folders": [] }))
        );
    }

    #[test]
    fn a_missing_root_keeps_the_added_folders() {
        let (_dir, base) = real_dir();
        let root = join(&base, "missing");
        let tracked = json!([{ "path": base, "name": "Base" }]);
        assert_eq!(
            answer(&project(&root, tracked)),
            Some(json!({ "folders": [{ "name": "Base", "path": base, "state": "plain" }] }))
        );
    }

    #[test]
    fn hands_back_what_it_cannot_be_sure_of() {
        let (_dir, root) = real_dir();
        assert_eq!(answer(&project("relative", json!([]))), None);
        assert_eq!(
            answer(&project(&root, json!([{ "path": "rel", "name": "x" }]))),
            None
        );
        fs::write(join(&root, "w.code-workspace"), "{}").expect("file");
        assert_eq!(answer(&project(&root, json!([]))), None);
        fs::remove_file(join(&root, "w.code-workspace")).expect("rm");
        fs::write(join(&root, "t3.json"), "{,}").expect("file");
        assert_eq!(answer(&project(&root, json!([]))), None);
        fs::write(join(&root, "t3.json"), r#"{"ignoreRepositories":["C:x"]}"#).expect("file");
        if cfg!(windows) {
            assert_eq!(answer(&project(&root, json!([]))), None);
        }
        fs::remove_file(join(&root, "t3.json")).expect("rm");
        fs::write(join(&root, ".gitmodules"), "path = a\rb").expect("file");
        assert_eq!(answer(&project(&root, json!([]))), None);
    }

    #[test]
    fn parses_gitmodules_like_node() {
        assert_eq!(
            gitmodules_paths(
                "[s]\n  path = \"a\\\\b/\" \npathx = c\n path=\n\u{a0}path\t=\td//\r\n"
            ),
            Some(vec!["a//b".to_string(), "d".to_string()])
        );
    }
}
