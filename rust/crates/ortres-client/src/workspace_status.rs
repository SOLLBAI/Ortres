//! Thread workspace status, ported from
//! `packages/client-runtime/src/workspaceStatus.ts`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadWorkspaceKind {
    Worktree,
    Checkout,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadWorkspaceStatus {
    Branch {
        branch: String,
        workspace: ThreadWorkspaceKind,
    },
    Detached {
        commit: Option<String>,
        workspace: ThreadWorkspaceKind,
    },
    NoRepository,
    Unknown,
}

pub struct ThreadWorkspaceStatusInput<'a> {
    pub branch: Option<&'a str>,
    /// `headCommit` (TS: optional, nullable)
    pub head_commit: Option<&'a str>,
    /// `worktreePath`
    pub worktree_path: Option<&'a str>,
    /// `isRepo` (TS: optional, nullable)
    pub is_repo: Option<bool>,
}

pub fn resolve_thread_workspace_status(
    input: &ThreadWorkspaceStatusInput<'_>,
) -> ThreadWorkspaceStatus {
    let workspace = if input.worktree_path.is_none() {
        ThreadWorkspaceKind::Checkout
    } else {
        ThreadWorkspaceKind::Worktree
    };
    if input.is_repo == Some(false) {
        return ThreadWorkspaceStatus::NoRepository;
    }
    if let Some(head_commit) = input.head_commit.filter(|commit| !commit.is_empty()) {
        return ThreadWorkspaceStatus::Detached {
            commit: Some(head_commit.to_string()),
            workspace,
        };
    }
    if let Some(branch) = input.branch.filter(|branch| !branch.is_empty()) {
        return ThreadWorkspaceStatus::Branch {
            branch: branch.to_string(),
            workspace,
        };
    }
    if input.is_repo == Some(true) {
        return ThreadWorkspaceStatus::Detached {
            commit: None,
            workspace,
        };
    }
    ThreadWorkspaceStatus::Unknown
}

pub fn short_workspace_commit(commit: &str) -> String {
    commit.chars().take(7).collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn resolve(
        branch: Option<&str>,
        head_commit: Option<&str>,
        worktree_path: Option<&str>,
        is_repo: Option<bool>,
    ) -> ThreadWorkspaceStatus {
        resolve_thread_workspace_status(&ThreadWorkspaceStatusInput {
            branch,
            head_commit,
            worktree_path,
            is_repo,
        })
    }

    #[test]
    fn names_the_branch_and_the_project_checkout() {
        assert_eq!(
            resolve(Some("main"), None, None, Some(true)),
            ThreadWorkspaceStatus::Branch {
                branch: "main".to_string(),
                workspace: ThreadWorkspaceKind::Checkout,
            }
        );
    }

    #[test]
    fn marks_a_linked_worktree() {
        assert_eq!(
            resolve(Some("fix/agents"), None, Some("/tmp/agents"), Some(true)),
            ThreadWorkspaceStatus::Branch {
                branch: "fix/agents".to_string(),
                workspace: ThreadWorkspaceKind::Worktree,
            }
        );
    }

    #[test]
    fn prefers_the_detached_commit_over_a_stale_thread_branch() {
        assert_eq!(
            resolve(Some("main"), Some("abcdef1234567890"), None, Some(true)),
            ThreadWorkspaceStatus::Detached {
                commit: Some("abcdef1234567890".to_string()),
                workspace: ThreadWorkspaceKind::Checkout,
            }
        );
    }

    #[test]
    fn reports_detached_head_without_a_readable_commit() {
        assert_eq!(
            resolve(None, None, Some("/tmp/agents"), Some(true)),
            ThreadWorkspaceStatus::Detached {
                commit: None,
                workspace: ThreadWorkspaceKind::Worktree,
            }
        );
    }

    #[test]
    fn reports_a_folder_that_is_not_a_repository() {
        assert_eq!(
            resolve(None, None, None, Some(false)),
            ThreadWorkspaceStatus::NoRepository
        );
        assert_eq!(
            resolve(Some("main"), Some("abc"), None, Some(false)),
            ThreadWorkspaceStatus::NoRepository
        );
    }

    #[test]
    fn stays_unknown_until_branch_or_repository_status_arrives() {
        assert_eq!(
            resolve(None, None, None, None),
            ThreadWorkspaceStatus::Unknown
        );
        assert_eq!(
            resolve(Some(""), Some(""), None, None),
            ThreadWorkspaceStatus::Unknown
        );
    }

    #[test]
    fn treats_empty_branch_as_detached_in_a_repository() {
        assert_eq!(
            resolve(Some("dev"), None, Some("/w"), None),
            ThreadWorkspaceStatus::Branch {
                branch: "dev".to_string(),
                workspace: ThreadWorkspaceKind::Worktree,
            }
        );
        assert_eq!(
            resolve(Some(""), None, None, Some(true)),
            ThreadWorkspaceStatus::Detached {
                commit: None,
                workspace: ThreadWorkspaceKind::Checkout,
            }
        );
    }

    #[test]
    fn shortens_a_detached_commit_for_display() {
        assert_eq!(short_workspace_commit("abcdef1234567890"), "abcdef1");
        assert_eq!(short_workspace_commit("abc"), "abc");
    }
}
