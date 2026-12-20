//! Worktree home resolution, ported from `packages/shared/src/devHome.ts`.

use std::fs;
use std::path::{Component, Path, PathBuf};

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(component.as_os_str());
                }
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        normalized
    }
}

fn resolve_path(cwd: &Path) -> PathBuf {
    if cwd.is_absolute() {
        normalize_lexical(cwd)
    } else {
        let current = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        normalize_lexical(&current.join(cwd))
    }
}

fn points_at_linked_worktree(git_file_contents: &str) -> bool {
    let Some(git_dir) = git_file_contents
        .lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix("gitdir:"))
    else {
        return false;
    };
    let git_dir = git_dir.trim();
    if git_dir.is_empty() {
        return false;
    }
    let normalized = git_dir.replace('\\', "/");
    let segments: Vec<&str> = normalized
        .split(['/', '\\'])
        .filter(|segment| !segment.is_empty())
        .collect();
    segments.len() >= 3 && segments.get(segments.len() - 2) == Some(&"worktrees")
}

pub fn resolve_git_worktree_path(cwd: &Path) -> Option<PathBuf> {
    let mut directory = resolve_path(cwd);
    loop {
        let git_path = directory.join(".git");
        match fs::metadata(&git_path) {
            Ok(metadata) => {
                if !metadata.is_file() {
                    return None;
                }
                let contents = fs::read_to_string(&git_path).unwrap_or_default();
                return points_at_linked_worktree(&contents).then_some(directory);
            }
            Err(_) => {
                let parent = directory.parent()?.to_path_buf();
                if parent == directory {
                    return None;
                }
                directory = parent;
            }
        }
    }
}

pub fn resolve_worktree_t3_home(cwd: &Path) -> Option<PathBuf> {
    resolve_git_worktree_path(cwd).map(|worktree| worktree.join(".t3"))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new() -> Self {
            let id = NEXT.fetch_add(1, Ordering::SeqCst);
            let root = std::env::temp_dir().join(format!(
                "ortres-dev-home-test-{}-{}",
                std::process::id(),
                id
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).expect("create temp root");
            Self(root)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_repo(root: &Path, kind: &str) -> PathBuf {
        let repo = root.join("repo");
        fs::create_dir_all(&repo).expect("create repo");
        match kind {
            "worktree" => {
                fs::write(repo.join(".git"), "gitdir: /elsewhere/.git/worktrees/x\n")
                    .expect("write git file");
            }
            "checkout" => {
                fs::create_dir_all(repo.join(".git")).expect("create git dir");
            }
            "submodule" => {
                fs::write(repo.join(".git"), "gitdir: ../.git/modules/sub\n")
                    .expect("write git file");
            }
            "bare-repo-worktree" => {
                fs::write(repo.join(".git"), "gitdir: /srv/myrepo.git/worktrees/x\n")
                    .expect("write git file");
            }
            "custom-common-dir-worktree" => {
                fs::write(
                    repo.join(".git"),
                    "gitdir: /srv/main/.git/worktrees/feature\n",
                )
                .expect("write git file");
            }
            "unreadable-git-file" => {
                fs::write(repo.join(".git"), "gitdir: /elsewhere/.git/worktrees/x\n")
                    .expect("write git file");
            }
            other => panic!("unknown repo kind {other}"),
        }
        repo
    }

    #[test]
    fn finds_linked_worktree_root_from_a_nested_directory() {
        let temp = TempRoot::new();
        let repo = make_repo(temp.path(), "worktree");
        let nested = repo.join("apps/web/src");
        fs::create_dir_all(&nested).expect("create nested dirs");
        assert_eq!(resolve_git_worktree_path(&nested), Some(repo.clone()));
        assert_eq!(resolve_worktree_t3_home(&nested), Some(repo.join(".t3")));
    }

    #[test]
    fn ignores_a_main_checkout_and_its_nested_directories() {
        let temp = TempRoot::new();
        let repo = make_repo(temp.path(), "checkout");
        let nested = repo.join("apps/web/src");
        fs::create_dir_all(&nested).expect("create nested dirs");
        assert_eq!(resolve_git_worktree_path(&repo), None);
        assert_eq!(resolve_git_worktree_path(&nested), None);
        assert_eq!(resolve_worktree_t3_home(&nested), None);
    }

    #[test]
    fn ignores_a_git_file_that_points_at_a_submodule() {
        let temp = TempRoot::new();
        let repo = make_repo(temp.path(), "submodule");
        let nested = repo.join("packages/pkg/src");
        fs::create_dir_all(&nested).expect("create nested dirs");
        assert_eq!(resolve_git_worktree_path(&nested), None);
        assert_eq!(resolve_worktree_t3_home(&nested), None);
    }

    #[test]
    fn finds_a_bare_repository_linked_worktree() {
        let temp = TempRoot::new();
        let repo = make_repo(temp.path(), "bare-repo-worktree");
        assert_eq!(resolve_git_worktree_path(&repo), Some(repo.clone()));
        assert_eq!(resolve_worktree_t3_home(&repo), Some(repo.join(".t3")));
    }

    #[test]
    fn finds_a_custom_common_dir_linked_worktree() {
        let temp = TempRoot::new();
        let repo = make_repo(temp.path(), "custom-common-dir-worktree");
        assert_eq!(resolve_git_worktree_path(&repo), Some(repo.clone()));
        assert_eq!(resolve_worktree_t3_home(&repo), Some(repo.join(".t3")));
    }

    #[test]
    fn accepts_an_existing_t3_directory_in_a_linked_worktree() {
        let temp = TempRoot::new();
        let repo = make_repo(temp.path(), "worktree");
        let t3 = repo.join(".t3");
        fs::create_dir_all(&t3).expect("create .t3");
        assert_eq!(
            resolve_worktree_t3_home(&repo.join("apps/desktop")),
            Some(t3)
        );
    }

    #[test]
    fn rejects_missing_git_markers_and_unreadable_content() {
        let temp = TempRoot::new();
        let directory = temp.path().join("plain");
        fs::create_dir_all(&directory).expect("create plain dir");
        assert_eq!(resolve_git_worktree_path(&directory), None);

        let repo = make_repo(temp.path(), "unreadable-git-file");
        assert_eq!(resolve_git_worktree_path(&repo), Some(repo.clone()));

        fs::write(repo.join(".git"), "").expect("truncate git file");
        assert_eq!(resolve_git_worktree_path(&repo), None);
    }
}
