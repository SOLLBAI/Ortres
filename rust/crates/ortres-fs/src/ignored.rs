//! `projects.listIgnoredFiles`, ported from `listIgnoredFiles` in
//! `apps/server/src/workspace/WorkspaceEntries.ts`. The caller runs git; this
//! module resolves the workspace root and turns git's output into the result.
//! `None` means Node answers.

use std::fs;

use ortres_paths::expand_home_path;
use serde_json::{Map, Value};

use crate::collation::alone;
use crate::metadata::namespaced_path;
use crate::read_file::{is_plain_root, resolve_absolute, separator};

/// `IGNORED_FILES_LIMIT` in WorkspaceEntries.ts.
pub const IGNORED_FILES_LIMIT: usize = 200;

/// The git arguments Node runs, in the workspace root.
pub const GIT_ARGS: &[&str] = &[
    "-c",
    "core.fsmonitor=false",
    "ls-files",
    "--others",
    "--ignored",
    "--exclude-standard",
    "--directory",
    "--no-empty-directory",
    "-z",
];

/// `normalizeWorkspaceRoot` when it succeeds: an existing directory. Each of its
/// errors, and a root that `is_plain_root` refuses, is `None`.
pub fn workspace_root(cwd: &str, home: &str) -> Option<String> {
    let expanded = expand_home_path(cwd, home);
    if !is_plain_root(&expanded) {
        return None;
    }
    let root = resolve_absolute(&expanded);
    fs::metadata(namespaced_path(&root))
        .ok()
        .filter(fs::Metadata::is_dir)
        .map(|_| root)
}

/// The result for git's `-z` output: files whose path contains `query` (any case),
/// sorted like JavaScript's `toSorted()`, the first 200 that are regular files.
pub fn select(stdout: &str, query: &str, root: &str) -> Option<Value> {
    let query = query.to_lowercase();
    let mut paths: Vec<&str> = stdout
        .split('\0')
        .filter(|entry| {
            !entry.is_empty() && !entry.ends_with('/') && entry.to_lowercase().contains(&query)
        })
        .collect();
    // JavaScript compares UTF-16 code units, not bytes.
    paths.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    let mut files = Vec::new();
    for path in paths.iter().take(IGNORED_FILES_LIMIT) {
        // `ProjectIgnoredFile.path` is trimmed; Node's schema would rewrite or refuse these.
        if path.starts_with(char::is_whitespace) || path.ends_with(char::is_whitespace) {
            if alone() {
                continue;
            }
            return None;
        }
        let joined = format!(
            "{root}{}{}",
            separator(),
            path.replace('/', &separator().to_string())
        );
        // lstat: a symlink usually points outside the workspace, where reads refuse to go.
        if let Ok(stat) = fs::symlink_metadata(namespaced_path(&joined))
            && stat.is_file()
        {
            let mut file = Map::new();
            file.insert("path".into(), Value::String((*path).to_string()));
            file.insert("byteLength".into(), Value::from(stat.len()));
            files.push(Value::Object(file));
        }
    }
    let mut result = Map::new();
    result.insert("files".into(), Value::Array(files));
    result.insert(
        "truncated".into(),
        Value::Bool(paths.len() > IGNORED_FILES_LIMIT),
    );
    Some(Value::Object(result))
}

/// Node's answer when git cannot list: not a repository, a timeout, a failed spawn.
pub fn empty() -> Value {
    serde_json::json!({ "files": [], "truncated": false })
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn filters_sorts_and_keeps_regular_files() {
        let dir = tempfile::tempdir().expect("dir");
        let root = fs::canonicalize(dir.path()).expect("root");
        let root = root
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_string();
        fs::create_dir_all(dir.path().join("src")).expect("src");
        for (name, body) in [
            ("b.log", "bb"),
            ("A.log", "a"),
            ("src/c.log", "ccc"),
            ("\u{e9}.log", ""),
            ("Z.LOG", "z"),
        ] {
            fs::write(dir.path().join(name), body).expect("write");
        }
        let stdout = "b.log\0A.log\0src/c.log\0build/\0gone.log\0\u{e9}.log\0Z.LOG\0.env\0";
        assert_eq!(
            select(stdout, "LOG", &root),
            Some(json!({ "files": [
                { "path": "A.log", "byteLength": 1 },
                { "path": "Z.LOG", "byteLength": 1 },
                { "path": "b.log", "byteLength": 2 },
                { "path": "src/c.log", "byteLength": 3 },
                { "path": "\u{e9}.log", "byteLength": 0 },
            ], "truncated": false }))
        );
    }

    #[test]
    fn caps_at_the_limit() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path().to_string_lossy().to_string();
        let stdout: String = (0..205).map(|n| format!("n-{n:03}.txt\0")).collect();
        let result = select(&stdout, "", &root).expect("answer");
        assert_eq!(result["truncated"], json!(true));
        assert_eq!(result["files"], json!([]));
    }

    #[test]
    fn sorts_by_utf16_code_units() {
        let mut paths = vec!["\u{ff61}", "\u{1f600}"];
        paths.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        // U+1F600 is a surrogate pair starting 0xD83D, below U+FF61.
        assert_eq!(paths, vec!["\u{1f600}", "\u{ff61}"]);
    }

    #[test]
    fn hands_back_paths_with_edge_whitespace() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path().to_string_lossy().to_string();
        assert_eq!(select(" edge.log\0", "", &root), None);
    }
}
