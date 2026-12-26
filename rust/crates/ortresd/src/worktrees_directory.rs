#![allow(dead_code)]
//! Ported from `apps/server/src/worktreesDirectory.ts`.

use std::path::Path;

use ortres_fs::read_file::{node_realpath, resolve_absolute, separator};
use ortres_paths::expand_home_path;

use crate::list_entries::{is_absolute, relative_path_of};

/// Null for filesystem roots or settings not absolute on this host, including synced foreign-platform paths.
pub fn resolve_worktrees_directory(setting: &str, default_dir: &str, home: &str) -> Option<String> {
    if setting.is_empty() {
        return Some(default_dir.to_string());
    }
    let expanded = expand_home_path(setting, home);
    if !is_absolute(&expanded) {
        return None;
    }
    let resolved = resolve_absolute(&expanded);
    if is_filesystem_root(&resolved) {
        None
    } else {
        Some(resolved)
    }
}

/// Callers re-check after resolving symlinks: a link can point at a root.
pub fn is_filesystem_root(directory: &str) -> bool {
    dirname(directory) == directory
}

pub fn managed_worktrees_directories(
    worktrees_directory: &str,
    previous_worktrees_directories: &[String],
    default_dir: &str,
    home: &str,
) -> Vec<String> {
    let mut directories = vec![default_dir.to_string()];
    for setting in std::iter::once(worktrees_directory)
        .chain(previous_worktrees_directories.iter().map(String::as_str))
    {
        if let Some(directory) = resolve_worktrees_directory(setting, default_dir, home)
            && !directories.contains(&directory)
        {
            directories.push(directory);
        }
    }
    directories
}

type SettingsSnapshot = (String, Vec<String>);

/// `settings` stands in for `ServerSettingsService.getSettings`; `None` is its failed-read fallback.
pub fn make_is_managed_worktree_path<'a>(
    default_dir: &str,
    home: &str,
    settings: impl Fn() -> Option<SettingsSnapshot> + 'a,
) -> impl Fn(&str) -> bool + 'a {
    let default_dir = default_dir.to_string();
    let home = home.to_string();
    move |worktree_path: &str| {
        // git resolves a relative path against the project, not the server cwd.
        if !is_absolute(worktree_path) {
            return false;
        }
        // Git and realPath disagree on .. after symlink traversal.
        if resolve_absolute(worktree_path) != worktree_path {
            return false;
        }
        let (worktrees_directory, previous_worktrees_directories) =
            settings().unwrap_or_else(|| (String::new(), Vec::new()));
        let roots = managed_worktrees_directories(
            &worktrees_directory,
            &previous_worktrees_directories,
            &default_dir,
            &home,
        )
        .into_iter()
        .map(|root| real_location(&root))
        .collect::<Vec<_>>();
        let candidate = real_location(worktree_path);
        roots
            .iter()
            .any(|root| is_managed_relative_path(root, &candidate))
    }
}

fn is_managed_relative_path(root: &str, candidate: &str) -> bool {
    if is_filesystem_root(root) {
        return false;
    }
    let relative = relative_path_of(root, candidate);
    if is_absolute(&relative) {
        return false;
    }
    let mut segments = relative.split(separator());
    let segment =
        |part: Option<&str>| matches!(part, Some(part) if !part.is_empty() && part != "..");
    matches!(
        (segments.next(), segments.next(), segments.next()),
        (first, second, None) if segment(first) && segment(second)
    )
}

// Match Git's symlink-following location: nearest real ancestor plus missing path components.
pub(crate) fn real_location(target: &str) -> String {
    match node_realpath(target) {
        Ok(real) => real,
        Err(_) => {
            let parent = dirname(target);
            if parent == target {
                target.to_string()
            } else {
                join(&real_location(&parent), basename(target))
            }
        }
    }
}

fn is_sep(character: char) -> bool {
    character == separator() || (cfg!(windows) && character == '/')
}

pub(crate) fn dirname(directory: &str) -> String {
    if directory.is_empty() {
        return ".".to_string();
    }
    if cfg!(windows) && directory.len() == 2 && directory.as_bytes()[1] == b':' {
        return ".".to_string();
    }
    match Path::new(directory).parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_string_lossy().into_owned(),
        Some(_) => ".".to_string(),
        None => directory.to_string(),
    }
}

pub(crate) fn basename(target: &str) -> &str {
    let trimmed = target.trim_end_matches(is_sep);
    if trimmed.is_empty() || (cfg!(windows) && trimmed.len() == 2 && trimmed.as_bytes()[1] == b':')
    {
        return "";
    }
    match trimmed.rfind(is_sep) {
        Some(index) => &trimmed[index + 1..],
        None => trimmed,
    }
}

pub(crate) fn join(base: &str, name: &str) -> String {
    if name.is_empty() {
        return base.to_string();
    }
    if base.ends_with(is_sep) {
        format!("{base}{name}")
    } else {
        format!("{base}{}{name}", separator())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn host_path(relative: &str) -> String {
        if cfg!(windows) {
            format!("C:\\{}", relative.replace('/', "\\"))
        } else {
            format!("/{relative}")
        }
    }

    fn filesystem_root() -> String {
        host_path("")
    }

    #[test]
    fn empty_setting_returns_default_even_when_relative() {
        assert_eq!(
            resolve_worktrees_directory("", "relative-default", &host_path("home/me")),
            Some("relative-default".to_string())
        );
    }

    #[test]
    fn relative_setting_is_rejected() {
        let home = host_path("home/me");
        assert_eq!(
            resolve_worktrees_directory("relative/worktrees", &host_path("default"), &home),
            None
        );
        assert_eq!(
            resolve_worktrees_directory("~someone/worktrees", &host_path("default"), &home),
            None
        );
    }

    #[test]
    fn tilde_expands_against_home() {
        let home = host_path("home/me");
        assert_eq!(
            resolve_worktrees_directory("~", &host_path("default"), &home),
            Some(home.clone())
        );
        assert_eq!(
            resolve_worktrees_directory("~/worktrees", &host_path("default"), &home),
            Some(host_path("home/me/worktrees"))
        );
    }

    #[test]
    fn absolute_setting_is_normalized() {
        let home = host_path("home/me");
        assert_eq!(
            resolve_worktrees_directory("~/a/../b/", &host_path("default"), &home),
            Some(host_path("home/me/b"))
        );
    }

    #[test]
    fn filesystem_root_setting_is_rejected() {
        let home = host_path("home/me");
        assert_eq!(
            resolve_worktrees_directory(&filesystem_root(), &host_path("default"), &home),
            None
        );
        let root_via_parent = format!("{}a{sep}..", host_path(""), sep = separator());
        assert_eq!(
            resolve_worktrees_directory(&root_via_parent, &host_path("default"), &home),
            None
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn foreign_platform_absolute_setting_is_rejected() {
        assert_eq!(
            resolve_worktrees_directory("C:\\worktrees", "/default", "/home/me"),
            None
        );
    }

    #[test]
    fn identifies_filesystem_roots() {
        assert!(is_filesystem_root(&filesystem_root()));
        assert!(!is_filesystem_root(&host_path("a")));
        assert!(!is_filesystem_root("a"));
        assert!(!is_filesystem_root(""));
    }

    #[test]
    fn managed_directories_keep_resolved_defaults_and_order() {
        let home = host_path("home/me");
        let default_dir = host_path("worktrees");
        let first = host_path("first");
        let second = host_path("second");

        assert_eq!(
            managed_worktrees_directories("", &[], &default_dir, &home),
            vec![default_dir.clone()]
        );

        let previous = vec![
            second.clone(),
            first.clone(),
            format!("{}/", host_path("first")),
            "relative".to_string(),
            filesystem_root(),
            default_dir.clone(),
            "".to_string(),
            second.clone(),
        ];
        assert_eq!(
            managed_worktrees_directories(&first, &previous, &default_dir, &home),
            vec![default_dir, first, second]
        );

        assert_eq!(
            managed_worktrees_directories("relative", &[], &host_path("worktrees"), &home),
            vec![host_path("worktrees")]
        );
    }

    #[test]
    fn managed_directories_dedupe_default_returned_by_empty_setting() {
        let home = host_path("home/me");
        let default_dir = host_path("worktrees");
        let previous = vec!["".to_string(), default_dir.clone()];
        assert_eq!(
            managed_worktrees_directories("", &previous, &default_dir, &home),
            vec![default_dir]
        );
    }

    #[test]
    fn accepts_normalized_root_repo_branch_with_missing_leaf_folders() {
        let temp = tempfile::tempdir().unwrap();
        let base = node_realpath(temp.path().to_str().unwrap()).unwrap();
        let root = join(&base, "worktrees");
        let home = join(&base, "home");
        let is_managed =
            make_is_managed_worktree_path(&root, &home, || Some((String::new(), Vec::new())));

        assert!(is_managed(&join(&join(&root, "repo"), "branch")));
    }

    #[test]
    fn rejects_relative_unnormalized_and_wrong_depth_paths() {
        let temp = tempfile::tempdir().unwrap();
        let base = node_realpath(temp.path().to_str().unwrap()).unwrap();
        let root = join(&base, "worktrees");
        let home = join(&base, "home");
        let is_managed =
            make_is_managed_worktree_path(&root, &home, || Some((String::new(), Vec::new())));

        assert!(!is_managed(&join("repo", "branch")));
        assert!(!is_managed(&root));
        assert!(!is_managed(&join(&root, "repo")));
        assert!(!is_managed(&join(
            &join(&join(&root, "repo"), "branch"),
            "extra"
        )));
        assert!(!is_managed(&format!(
            "{root}{sep}repo{sep}..{sep}repo{sep}branch",
            sep = separator()
        )));
        assert!(!is_managed(&format!(
            "{root}{sep}repo{sep}branch{sep}",
            sep = separator()
        )));
        assert!(!is_managed(&join(&root, "..")));
    }

    #[test]
    fn checks_current_and_previous_roots_and_falls_back_when_settings_fail() {
        let temp = tempfile::tempdir().unwrap();
        let base = node_realpath(temp.path().to_str().unwrap()).unwrap();
        let default_dir = join(&base, "worktrees");
        let home = join(&base, "home");
        let current = join(&base, "current");
        let previous = join(&base, "previous");
        let current_path = join(&join(&current, "repo"), "branch");
        let previous_path = join(&join(&previous, "repo"), "branch");
        let default_path = join(&join(&default_dir, "repo"), "branch");
        let settings = RefCell::new(Some((current.clone(), vec![previous.clone()])));
        let is_managed =
            make_is_managed_worktree_path(&default_dir, &home, || settings.borrow().clone());

        assert!(is_managed(&default_path));
        assert!(is_managed(&current_path));
        assert!(is_managed(&previous_path));

        *settings.borrow_mut() = None;
        assert!(is_managed(&default_path));
        assert!(!is_managed(&current_path));
        assert!(!is_managed(&previous_path));

        *settings.borrow_mut() = Some(("relative".to_string(), vec![filesystem_root()]));
        assert!(is_managed(&default_path));
        assert!(!is_managed(&current_path));
    }

    #[test]
    fn rechecks_settings_for_every_call() {
        let temp = tempfile::tempdir().unwrap();
        let base = node_realpath(temp.path().to_str().unwrap()).unwrap();
        let default_dir = join(&base, "worktrees");
        let home = join(&base, "home");
        let custom = join(&base, "custom");
        let custom_path = join(&join(&custom, "repo"), "branch");
        let settings = RefCell::new((String::new(), Vec::new()));
        let is_managed =
            make_is_managed_worktree_path(&default_dir, &home, || Some(settings.borrow().clone()));

        assert!(!is_managed(&custom_path));
        *settings.borrow_mut() = (custom, Vec::new());
        assert!(is_managed(&custom_path));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_that_escapes_a_managed_root() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let base = node_realpath(temp.path().to_str().unwrap()).unwrap();
        let root = join(&base, "worktrees");
        let outside = join(&base, "outside");
        let home = join(&base, "home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let linked_repo = join(&root, "repo");
        symlink(&outside, &linked_repo).unwrap();
        let is_managed =
            make_is_managed_worktree_path(&root, &home, || Some((String::new(), Vec::new())));

        assert!(!is_managed(&join(&linked_repo, "branch")));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_root_that_resolves_to_filesystem_root() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let base = node_realpath(temp.path().to_str().unwrap()).unwrap();
        let root_link = join(&base, "root-link");
        symlink("/", &root_link).unwrap();
        let home = join(&base, "home");
        let is_managed =
            make_is_managed_worktree_path(&root_link, &home, || Some((String::new(), Vec::new())));

        assert!(!is_managed("/repo/branch"));
    }
}
