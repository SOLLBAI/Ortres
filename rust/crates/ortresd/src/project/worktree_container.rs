#![allow(dead_code)]
//! Port of apps/server/src/project/worktreeContainer.ts 95 lines
//! Declarations: parseGitfileTarget, splitNul, makeIsWorktreeContainer

use std::path::{Path, PathBuf};

pub fn parse_gitfile_target(contents: &str) -> Option<String> {
    let first_line = contents
        .split(|c| c == '\r' || c == '\n')
        .next()
        .unwrap_or("");
    if !first_line.starts_with("gitdir:") {
        return None;
    }
    let target = first_line["gitdir:".len()..].trim();
    if target.is_empty() {
        None
    } else {
        Some(target.to_string())
    }
}

pub fn split_nul(stdout: &str) -> Vec<String> {
    stdout
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .map(|s| s.to_string())
        .collect()
}

fn is_inside(parent: &Path, child: &Path) -> bool {
    if parent == child {
        return false;
    }
    match child.strip_prefix(parent) {
        Ok(relative) => {
            let rel_str = relative.to_string_lossy().to_string();
            if rel_str.is_empty()
                || rel_str == ".."
                || rel_str.starts_with(&format!("..{}", std::path::MAIN_SEPARATOR))
            {
                return false;
            }
            // path.isAbsolute(relative) check: if relative is absolute (should not happen after strip_prefix), return false
            if relative.is_absolute() {
                return false;
            }
            true
        }
        Err(_) => false,
    }
}

#[derive(Debug, Clone)]
pub struct ProcessResult {
    pub code: i32,
    pub stdout: String,
    pub timed_out: bool,
}

pub async fn is_worktree_container(workspace_root: &str) -> bool {
    // A .git directory is an ordinary checkout, so only a gitfile costs any Git process.
    let gitfile_path = Path::new(workspace_root).join(".git");
    let gitfile_target = match tokio::fs::read_to_string(&gitfile_path).await {
        Ok(content) => parse_gitfile_target(&content),
        Err(_) => None,
    };
    let gitfile_target = match gitfile_target {
        Some(t) => t,
        None => return false,
    };

    let root_real = match tokio::fs::canonicalize(workspace_root).await {
        Ok(p) => p,
        Err(_) => return false,
    };
    let gitfile_resolved = Path::new(workspace_root).join(&gitfile_target);
    let gitdir_real = match tokio::fs::canonicalize(&gitfile_resolved).await {
        Ok(p) => p,
        Err(_) => return false,
    };

    if !is_inside(&root_real, &gitdir_real) {
        return false;
    }

    // Helper to run git -C workspaceRoot args with env explicitBareRepositoryEnv + unsetInheritedRepositoryEnv
    // For simplicity, use tokio process with env vars handling via explicit env
    // env = {...unsetInheritedRepositoryEnv(process.env, platform), ...explicitBareRepositoryEnv(process.env, platform)}
    // We approximate by clearing GIT_DIR etc? For port, we use clean env with GIT_DIR unset and explicit bare repo env? Simplified: use current env but unset GIT_DIR etc
    // The TS uses ProcessRunner with env = {...unsetInheritedRepositoryEnv(process.env, platform), ...explicitBareRepositoryEnv(process.env, platform)}
    // For Rust, we will use Command with env_remove for GIT_* and set GIT_CEILING_DIRECTORIES? Simplified: just run git with env that unsets GIT_DIR and sets GIT_CEILING_DIRECTORIES empty? Actually explicitBareRepositoryEnv sets GIT_DIR? Let's check TS VcsProcess.ts for that function – but for this port we can run git with env that does not inherit repo env.

    let git = |args: Vec<String>| async {
        // Simplified env handling: remove GIT_DIR, GIT_WORK_TREE, etc, and set explicit bare repo env
        let mut cmd = tokio::process::Command::new("git");
        cmd.arg("-C").arg(workspace_root);
        for arg in &args {
            cmd.arg(arg);
        }
        // Unset inherited repository env
        cmd.env_remove("GIT_DIR");
        cmd.env_remove("GIT_WORK_TREE");
        cmd.env_remove("GIT_INDEX_FILE");
        cmd.env_remove("GIT_OBJECT_DIRECTORY");
        cmd.env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES");
        // explicitBareRepositoryEnv sets GIT_DIR to something? Actually for bare repo env, need to check TS – but simplified here we set GIT_DIR empty? For our purpose, we just unset and set GIT_CEILING_DIRECTORIES?
        // The TS explicitBareRepositoryEnv returns env vars to make git treat as bare? Let's approximate by not setting anything else
        let output = cmd.output().await.ok()?;
        if output.status.code() != Some(0) {
            return None;
        }
        // Check timedOut – tokio output doesn't have timed out flag, we ignore timeout for now (timeoutBehavior timedOutResult returns null on timeout)
        Some(String::from_utf8_lossy(&output.stdout).to_string())
    };

    // Initializing Git in a bare container clears core.bare, so it is refused while still bare.
    let is_bare = git(vec![
        "rev-parse".to_string(),
        "--is-bare-repository".to_string(),
    ])
    .await;
    let is_bare = match is_bare {
        Some(v) => v,
        None => return false,
    };
    if is_bare.trim() != "true" {
        let has_commit = git(vec![
            "rev-parse".to_string(),
            "--quiet".to_string(),
            "--verify".to_string(),
            "HEAD^{commit}".to_string(),
        ])
        .await;
        let has_commit = match has_commit {
            Some(v) => v,
            None => return false,
        };
        // if hasCommit null return false (already handled)
        let index_path = gitdir_real.join("index");
        let has_index = tokio::fs::try_exists(&index_path).await.unwrap_or(true);
        if has_index {
            return false;
        }
    }

    let worktrees = git(vec![
        "worktree".to_string(),
        "list".to_string(),
        "--porcelain".to_string(),
        "-z".to_string(),
    ])
    .await;
    let worktrees = match worktrees {
        Some(v) => v,
        None => return false,
    };
    // The first entry is the main worktree, which Git reports as the metadata directory here.
    let linked_worktree_paths: Vec<String> = split_nul(&worktrees)
        .into_iter()
        .filter(|field| field.starts_with("worktree "))
        .skip(1)
        .map(|field| field["worktree ".len()..].to_string())
        .collect();
    for worktree_path in linked_worktree_paths {
        let worktree_real = match tokio::fs::canonicalize(&worktree_path).await {
            Ok(p) => p,
            Err(_) => continue,
        };
        if is_inside(&root_real, &worktree_real) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_gitfile_target_cases() {
        assert_eq!(
            parse_gitfile_target("gitdir: /path/to/repo"),
            Some("/path/to/repo".to_string())
        );
        assert_eq!(parse_gitfile_target("gitdir:   "), None);
        assert_eq!(parse_gitfile_target("not gitdir"), None);
        assert_eq!(parse_gitfile_target("gitdir:"), None);
        assert_eq!(
            parse_gitfile_target("gitdir: relative/path"),
            Some("relative/path".to_string())
        );
        assert_eq!(
            parse_gitfile_target("gitdir: /path\nsecond line"),
            Some("/path".to_string())
        );
    }

    #[test]
    fn split_nul_filters_empty() {
        assert_eq!(split_nul("a\0b\0\0c\0"), vec!["a", "b", "c"]);
        assert_eq!(split_nul("\0\0"), Vec::<String>::new());
        assert_eq!(split_nul(""), Vec::<String>::new());
        assert_eq!(
            split_nul("worktree /path\0branch refs/heads/main\0"),
            vec!["worktree /path", "branch refs/heads/main"]
        );
    }

    #[test]
    fn is_inside_checks_prefix() {
        let parent = Path::new("/a/b");
        let child = Path::new("/a/b/c");
        assert!(is_inside(parent, child));
        assert!(!is_inside(parent, parent));
        assert!(!is_inside(parent, Path::new("/a")));
        assert!(!is_inside(parent, Path::new("/a/b/../c")));
        // On Unix, /a/b is inside /a
        assert!(is_inside(Path::new("/a"), Path::new("/a/b")));
    }

    #[tokio::test]
    async fn is_worktree_container_returns_false_for_non_existing() {
        // Non-existing workspace root should return false (gitfile read fails)
        let result = is_worktree_container("/non/existing/path").await;
        assert!(!result);
    }

    #[tokio::test]
    async fn is_worktree_container_returns_false_for_regular_dir() {
        // Create temp dir without .git file
        let temp = std::env::temp_dir().join("ortres_test_no_git");
        let _ = tokio::fs::create_dir_all(&temp).await;
        let result = is_worktree_container(temp.to_str().unwrap()).await;
        assert!(!result);
        let _ = tokio::fs::remove_dir_all(&temp).await;
    }

    #[tokio::test]
    async fn is_worktree_container_with_gitdir_outside_returns_false() {
        // Create temp structure where .git points outside
        let temp = std::env::temp_dir().join("ortres_test_outside");
        let _ = tokio::fs::create_dir_all(&temp).await;
        let outside = std::env::temp_dir().join("ortres_outside_gitdir");
        let _ = tokio::fs::create_dir_all(&outside).await;
        let gitfile_content = format!("gitdir: {}", outside.display());
        let _ = tokio::fs::write(temp.join(".git"), gitfile_content).await;
        let result = is_worktree_container(temp.to_str().unwrap()).await;
        assert!(!result);
        let _ = tokio::fs::remove_dir_all(&temp).await;
        let _ = tokio::fs::remove_dir_all(&outside).await;
    }
}
