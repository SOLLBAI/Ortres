//! The tracked-repository half of `getTurnDiff` (`CheckpointDiffQuery.ts`): `nestedScopePaths`
//! (`CheckpointService.ts`) and `repositoryDiffs`, with the Node `path` functions they rely on.
//!
//! Every git run only reads. A run Rust cannot read hands the whole request back; a typed git
//! failure is copied where Node catches it (`repositoryDiffs` logs it and skips the repository).

use std::collections::{HashMap, HashSet};

use futures::stream::{self, StreamExt};
use ortres_fs::metadata::namespaced_path;
use ortres_fs::read_file::{is_plain_root, node_realpath, resolve_absolute};
use serde_json::Value;

use crate::checkpoint_diff::repository_diff_json;
use crate::list_folders::gitmodules_paths;
use crate::methods::is_untrimmed;
use crate::turn_diff_authored::Run;

/// `REPOSITORY_DIFF_CONCURRENCY`.
const REPOSITORY_DIFF_CONCURRENCY: usize = 6;

/// A scope with a `repositoryPath`, as `repositoryDiffs` reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryScope {
    pub id: String,
    pub cwd: String,
    pub label: Option<String>,
    pub repository_path: String,
    /// `repositoryDiffRange`'s `(from, to)` refs; `None` when no turn in the range changed it.
    pub range: Option<(String, String)>,
}

/// The excluded nested paths per scope id (`NestedScopePaths`).
pub type NestedScopePaths = HashMap<String, Vec<String>>;

fn separator() -> u16 {
    if cfg!(windows) {
        u16::from(b'\\')
    } else {
        u16::from(b'/')
    }
}

fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn from_utf16(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

/// `path.win32.relative` for two paths `path.win32.resolve` leaves as they are.
fn relative_win32(from_orig: &str, to_orig: &str) -> String {
    if from_orig == to_orig {
        return String::new();
    }
    let from_lower = from_orig.to_lowercase();
    let to_lower = to_orig.to_lowercase();
    if from_lower == to_lower {
        return String::new();
    }
    let from_orig16 = utf16(from_orig);
    let to_orig16 = utf16(to_orig);
    let from = utf16(&from_lower);
    let to = utf16(&to_lower);

    if from_orig16.len() != from.len() || to_orig16.len() != to.len() {
        // Lowercasing changed a length: Node compares segment by segment.
        let split = |text: &str| {
            let mut parts: Vec<String> = text.split('\\').map(str::to_string).collect();
            if parts.last().is_some_and(String::is_empty) {
                parts.pop();
            }
            parts
        };
        let from_split = split(from_orig);
        let to_split = split(to_orig);
        let length = from_split.len().min(to_split.len());
        let mut i = 0;
        while i < length && from_split[i].to_lowercase() == to_split[i].to_lowercase() {
            i += 1;
        }
        if i == 0 {
            return to_orig.to_string();
        }
        if i == length {
            if to_split.len() > length {
                return to_split[i..].join("\\");
            }
            if from_split.len() > length {
                return format!("{}..", "..\\".repeat(from_split.len() - 1 - i));
            }
            return String::new();
        }
        return format!(
            "{}{}",
            "..\\".repeat(from_split.len() - i),
            to_split[i..].join("\\")
        );
    }

    let backslash = u16::from(b'\\');
    let mut from_start = 0;
    while from_start < from.len() && from[from_start] == backslash {
        from_start += 1;
    }
    let mut from_end = from.len();
    while from_end > from_start + 1 && from[from_end - 1] == backslash {
        from_end -= 1;
    }
    let from_len = from_end - from_start;
    let mut to_start = 0;
    while to_start < to.len() && to[to_start] == backslash {
        to_start += 1;
    }
    let mut to_end = to.len();
    while to_end > to_start + 1 && to[to_end - 1] == backslash {
        to_end -= 1;
    }
    let to_len = to_end - to_start;

    let length = from_len.min(to_len);
    let mut last_common_sep: Option<usize> = None;
    let mut i = 0;
    while i < length {
        let code = from[from_start + i];
        if code != to[to_start + i] {
            break;
        }
        if code == backslash {
            last_common_sep = Some(i);
        }
        i += 1;
    }
    let last_common_sep = if i != length {
        match last_common_sep {
            Some(index) => index,
            None => return to_orig.to_string(),
        }
    } else {
        if to_len > length {
            if to[to_start + i] == backslash {
                return from_utf16(&to_orig16[to_start + i + 1..]);
            }
            if i == 2 {
                return from_utf16(&to_orig16[to_start + i..]);
            }
        }
        let mut last = last_common_sep;
        if from_len > length {
            if from[from_start + i] == backslash {
                last = Some(i);
            } else if i == 2 {
                last = Some(3);
            }
        }
        last.unwrap_or(0)
    };

    let mut out = String::new();
    for index in from_start + last_common_sep + 1..=from_end {
        if index == from_end || from.get(index) == Some(&backslash) {
            out.push_str(if out.is_empty() { ".." } else { "\\.." });
        }
    }
    let mut to_start = to_start + last_common_sep;
    if !out.is_empty() {
        return format!(
            "{out}{}",
            from_utf16(&to_orig16[to_start.min(to_end)..to_end])
        );
    }
    if to_orig16.get(to_start) == Some(&backslash) {
        to_start += 1;
    }
    from_utf16(&to_orig16[to_start.min(to_end)..to_end])
}

/// `path.posix.relative` for two resolved paths.
fn relative_posix(from: &str, to: &str) -> String {
    if from == to {
        return String::new();
    }
    let slash = u16::from(b'/');
    let from = utf16(from);
    let to = utf16(to);
    let from_len = from.len() - 1;
    let to_len = to.len() - 1;
    let length = from_len.min(to_len);
    let mut last_common_sep: Option<usize> = None;
    let mut i = 0;
    while i < length {
        let code = from[1 + i];
        if code != to[1 + i] {
            break;
        }
        if code == slash {
            last_common_sep = Some(i);
        }
        i += 1;
    }
    if i == length {
        if to_len > length {
            if to[1 + i] == slash {
                return from_utf16(&to[1 + i + 1..]);
            }
            if i == 0 {
                return from_utf16(&to[1 + i..]);
            }
        } else if from_len > length {
            if from[1 + i] == slash {
                last_common_sep = Some(i);
            } else if i == 0 {
                last_common_sep = Some(0);
            }
        }
    }
    // `lastCommonSep` is -1 when unset: the loop then starts at 1 + -1 + 1.
    let (loop_start, to_slice) = match last_common_sep {
        Some(index) => (1 + index + 1, 1 + index),
        None => (1, 0),
    };
    let mut out = String::new();
    for index in loop_start..=from.len() {
        if index == from.len() || from.get(index) == Some(&slash) {
            out.push_str(if out.is_empty() { ".." } else { "/.." });
        }
    }
    format!("{out}{}", from_utf16(&to[to_slice..]))
}

/// `path.relative` for two resolved absolute paths.
fn relative(from: &str, to: &str) -> String {
    if cfg!(windows) {
        relative_win32(from, to)
    } else {
        relative_posix(from, to)
    }
}

/// `path.isAbsolute`.
fn is_absolute(path: &str) -> bool {
    if cfg!(windows) {
        let bytes = path.as_bytes();
        path.starts_with(['/', '\\'])
            || (bytes.len() > 2
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && matches!(bytes[2], b'/' | b'\\'))
    } else {
        path.starts_with('/')
    }
}

/// `path.basename` without a suffix.
pub(crate) fn basename(path: &str) -> String {
    let units = utf16(path);
    let mut start = 0;
    let is_sep = |unit: u16| unit == u16::from(b'/') || (cfg!(windows) && unit == u16::from(b'\\'));
    if cfg!(windows)
        && units.len() >= 2
        && u8::try_from(units[0]).is_ok_and(|byte| byte.is_ascii_alphabetic())
        && units[1] == u16::from(b':')
    {
        start = 2;
    }
    let mut end = units.len();
    while end > start && is_sep(units[end - 1]) {
        end -= 1;
    }
    let mut begin = end;
    while begin > start && !is_sep(units[begin - 1]) {
        begin -= 1;
    }
    from_utf16(&units[begin..end])
}

/// `path.relative(from, to).split(path.sep).join("/")` for two scope folders; `None` for a folder
/// this port does not resolve exactly.
fn slash_relative(from: &str, to: &str) -> Option<String> {
    if from == to {
        return Some(String::new());
    }
    if !is_plain_root(from) || !is_plain_root(to) {
        return None;
    }
    let relative = relative(&resolve_absolute(from), &resolve_absolute(to));
    let sep = char::from_u32(u32::from(separator())).unwrap_or('/');
    Some(relative.split(sep).collect::<Vec<_>>().join("/"))
}

/// `fileSystem.realPath(cwd)`, falling back to `path.resolve(cwd)`.
fn real_or_resolved(cwd: &str) -> Option<String> {
    if !is_plain_root(cwd) {
        return None;
    }
    let real = node_realpath(cwd).unwrap_or_else(|_| resolve_absolute(cwd));
    is_plain_root(&real).then_some(real)
}

/// `readFileString(join(folder, ".gitmodules"))`, any failure read as `""`. Text that is not
/// UTF-8 hands back.
fn read_gitmodules(folder: &str) -> Option<String> {
    let sep = char::from_u32(u32::from(separator())).unwrap_or('/');
    let path = if folder.ends_with(sep) {
        format!("{folder}.gitmodules")
    } else {
        format!("{folder}{sep}.gitmodules")
    };
    match std::fs::read(namespaced_path(&path)) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes).ok()?;
            Some(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
        }
        Err(_) => Some(String::new()),
    }
}

/// `nestedScopePaths`: for each scope, the other scopes inside its folder (not submodules), as
/// `/`-separated paths from it. `None` hands back.
pub fn nested_scope_paths(scopes: &[(String, String)]) -> Option<NestedScopePaths> {
    let resolved = scopes
        .iter()
        .map(|(id, cwd)| Some((id.as_str(), real_or_resolved(cwd)?)))
        .collect::<Option<Vec<_>>>()?;
    let sep = char::from_u32(u32::from(separator())).unwrap_or('/');
    let parent_prefix = format!("..{sep}");
    let mut nested = NestedScopePaths::new();
    for (outer_id, outer) in &resolved {
        let inside: Vec<String> = resolved
            .iter()
            .filter_map(|(_, inner)| {
                let relative = relative(outer, inner);
                (!(relative.is_empty()
                    || relative == ".."
                    || relative.starts_with(&parent_prefix)
                    || is_absolute(&relative)))
                .then(|| relative.split(sep).collect::<Vec<_>>().join("/"))
            })
            .collect();
        if inside.is_empty() {
            continue;
        }
        let submodules: HashSet<String> = gitmodules_paths(&read_gitmodules(outer)?)?
            .into_iter()
            .collect();
        let mut seen = HashSet::new();
        let excluded: Vec<String> = inside
            .into_iter()
            .filter(|relative| seen.insert(relative.clone()))
            .filter(|relative| !submodules.contains(relative))
            .collect();
        if !excluded.is_empty() {
            nested.insert((*outer_id).to_string(), excluded);
        }
    }
    Some(nested)
}

/// Whether the repository changed in its range (a non-empty numstat). `Some(false)` also covers
/// what Node logs and skips: a failed numstat, or a folder that is no longer there.
async fn changed(
    git: &str,
    scope: &RepositoryScope,
    exclude_paths: &[String],
    ignore_whitespace: bool,
) -> Option<bool> {
    let Some((from, to)) = &scope.range else {
        return Some(false);
    };
    // `vcsRegistry.resolve` finds no repository there: a typed failure Node skips.
    if !std::path::Path::new(&scope.cwd).is_dir() {
        return Some(false);
    }
    let turn_start = crate::turn_diff::resolve_turn_start(git, &scope.cwd, from, to).await?;
    match crate::turn_diff_authored::numstat(
        git,
        &scope.cwd,
        &turn_start,
        to,
        ignore_whitespace,
        exclude_paths,
    )
    .await
    {
        Run::Ok { stdout, .. } => Some(!stdout.is_empty()),
        Run::Failed => Some(false),
        Run::Unknown => None,
    }
}

/// `repositoryDiffs`: the changed repositories' patches, sharing `max_bytes`. `None` hands back.
pub async fn repository_diffs(
    git: &str,
    scopes: &[RepositoryScope],
    nested: &NestedScopePaths,
    thread_cwd: &str,
    ignore_whitespace: bool,
    max_bytes: usize,
) -> Option<Vec<Value>> {
    let no_exclusions = Vec::new();
    let exclusions = |scope: &RepositoryScope| nested.get(&scope.id).unwrap_or(&no_exclusions);
    // Owned inputs: the RPC future must be `Send` for any lifetime, which borrowed stream
    // items do not prove.
    let jobs: Vec<(String, RepositoryScope, Vec<String>)> = scopes
        .iter()
        .map(|scope| (git.to_string(), scope.clone(), exclusions(scope).clone()))
        .collect();
    let changed: Vec<Option<bool>> = stream::iter(jobs)
        .map(|(git, scope, exclude_paths)| async move {
            changed(&git, &scope, &exclude_paths, ignore_whitespace).await
        })
        .buffered(REPOSITORY_DIFF_CONCURRENCY)
        .collect()
        .await;
    let changed = changed.into_iter().collect::<Option<Vec<bool>>>()?;

    let mut repositories = Vec::new();
    let mut remaining = max_bytes;
    for (scope, _) in scopes.iter().zip(changed).filter(|(_, changed)| *changed) {
        let Some((from, to)) = &scope.range else {
            continue;
        };
        // A failed patch is logged and read as "" by Node.
        let diff = crate::turn_diff::patch(
            git,
            &scope.cwd,
            from,
            to,
            ignore_whitespace,
            exclusions(scope),
            remaining,
        )
        .await?
        .unwrap_or_default();
        if diff.is_empty() {
            continue;
        }
        remaining = remaining.saturating_sub(diff.len());
        let name = scope.label.clone().unwrap_or_else(|| basename(&scope.cwd));
        // `ThreadTurnRepositoryDiff` needs both trimmed and non-empty, or Node fails the result.
        if [&name, &scope.repository_path]
            .iter()
            .any(|text| text.is_empty() || !is_untrimmed(text))
        {
            return None;
        }
        let relative_path = slash_relative(thread_cwd, &scope.cwd)?;
        repositories.push(repository_diff_json(
            &name,
            &scope.repository_path,
            &relative_path,
            &diff,
        ));
    }
    Some(repositories)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn relative_matches_node_win32() {
        // Outputs of Node 24's `path.win32.relative` on the same inputs.
        let cases = [
            ("C:\\w\\app", "C:\\w\\app\\api", "api"),
            ("C:\\w\\app", "C:\\W\\APP\\api", "api"),
            ("C:\\w\\app\\api", "C:\\w\\app", ".."),
            ("C:\\w\\app\\api", "C:\\w\\lib", "..\\..\\lib"),
            ("C:\\w\\app", "D:\\x", "D:\\x"),
            ("C:\\", "C:\\x", "x"),
            ("C:\\x\\y", "C:\\", "..\\.."),
            ("C:\\w\\app", "C:\\w\\application", "..\\application"),
            ("C:\\w\\app", "C:\\w\\app", ""),
            ("C:\\Users\\Người\\a", "C:\\Users\\NGƯỜI\\a\\b", "b"),
            // `İ` lowercases to two code units: Node compares segments.
            ("C:\\İ\\a", "C:\\i̇\\a\\b", "b"),
            ("C:\\İ\\a", "C:\\x", "..\\..\\x"),
        ];
        for (from, to, expected) in cases {
            assert_eq!(relative_win32(from, to), expected, "{from} -> {to}");
        }
    }

    #[test]
    fn relative_matches_node_posix() {
        let cases = [
            ("/w/app", "/w/app/api", "api"),
            ("/w/app/api", "/w/app", ".."),
            ("/w/app/api", "/w/lib", "../../lib"),
            ("/", "/x", "x"),
            ("/x/y", "/", "../.."),
            ("/w/app", "/w/application", "../application"),
            ("/w/App", "/w/app", "../app"),
        ];
        for (from, to, expected) in cases {
            assert_eq!(relative_posix(from, to), expected, "{from} -> {to}");
        }
    }

    #[test]
    fn basename_matches_node() {
        assert_eq!(basename("/w/app/api"), "api");
        assert_eq!(basename("/w/app/api/"), "api");
        if cfg!(windows) {
            assert_eq!(basename("C:\\w\\api"), "api");
            assert_eq!(basename("C:\\w\\api\\"), "api");
            assert_eq!(basename("C:\\"), "");
            assert_eq!(basename("C:api"), "api");
        }
    }

    #[test]
    fn nested_scope_paths_excludes_inner_repositories_but_not_submodules() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = node_realpath(&dir.path().to_string_lossy()).expect("realpath");
        let sep = std::path::MAIN_SEPARATOR;
        let join = |parts: &[&str]| {
            let mut path = root.clone();
            for part in parts {
                path.push(sep);
                path.push_str(part);
            }
            path
        };
        for folder in [["app", "api"], ["app", "sub"], ["lib", "x"]] {
            std::fs::create_dir_all(join(&folder)).expect("mkdir");
        }
        std::fs::write(
            join(&["app", ".gitmodules"]),
            "[submodule \"sub\"]\n\tpath = sub\n",
        )
        .expect("gitmodules");
        let scopes = [
            ("root", join(&["app"])),
            ("api", join(&["app", "api"])),
            ("sub", join(&["app", "sub"])),
            ("lib", join(&["lib", "x"])),
            // A folder that is gone resolves with `path.resolve`.
            ("gone", join(&["app", "gone", "deep"])),
        ]
        .map(|(id, cwd)| (id.to_string(), cwd));
        let nested = nested_scope_paths(&scopes).expect("nested");
        assert_eq!(
            nested,
            HashMap::from([(
                "root".to_string(),
                vec!["api".to_string(), "gone/deep".to_string()]
            )])
        );
        assert_eq!(
            slash_relative(&join(&["app"]), &join(&["lib", "x"])),
            Some("../lib/x".to_string())
        );
        assert_eq!(slash_relative("relative", &join(&["app"])), None);
    }
}
