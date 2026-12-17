/// The two `VcsRef` fields this module reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcsRefName {
    pub name: String,
    /// `isDefault`
    pub is_default: bool,
}

pub fn scheduled_task_worktree_base_ref(base_ref: &str, refs: &[VcsRefName]) -> String {
    // 1. picked = base_ref.trim() ; JS trim same as Rust trim for branch names (per spec)
    let picked = base_ref.trim();
    if !picked.is_empty() {
        return picked.to_owned();
    }
    // 2. first ref with is_default
    for r in refs {
        if r.is_default {
            return r.name.clone();
        }
    }
    // 3. for name in ["main", "master"] search refs for exact or origin/<name>
    for candidate in ["main", "master"] {
        let origin = format!("origin/{candidate}");
        for r in refs {
            if r.name == candidate || r.name == origin {
                return r.name.clone();
            }
        }
    }
    // 4. otherwise "main"
    "main".to_owned()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn r(name: &str) -> VcsRefName {
        VcsRefName {
            name: name.to_owned(),
            is_default: false,
        }
    }

    fn r_default(name: &str) -> VcsRefName {
        VcsRefName {
            name: name.to_owned(),
            is_default: true,
        }
    }

    #[test]
    fn scheduled_task_worktree_tests() {
        // helper to accept ref(name) or ref(name,true)
        let rr = |name: &str| r(name);
        let rd = |name: &str| r_default(name);

        assert_eq!(
            scheduled_task_worktree_base_ref(" release ", &[rd("master")]),
            "release"
        );
        assert_eq!(
            scheduled_task_worktree_base_ref("", &[rr("feature"), rd("master")]),
            "master"
        );
        assert_eq!(
            scheduled_task_worktree_base_ref(" ", &[rd("origin/develop")]),
            "origin/develop"
        );
        assert_eq!(
            scheduled_task_worktree_base_ref("", &[rr("feature"), rr("master")]),
            "master"
        );
        assert_eq!(
            scheduled_task_worktree_base_ref("", &[rr("origin/master")]),
            "origin/master"
        );
        assert_eq!(
            scheduled_task_worktree_base_ref("", &[rr("master"), rr("main")]),
            "main"
        );
        assert_eq!(scheduled_task_worktree_base_ref("", &[]), "main");
        assert_eq!(
            scheduled_task_worktree_base_ref("", &[rr("origin/main"), rr("main")]),
            "origin/main"
        );
        assert_eq!(
            scheduled_task_worktree_base_ref("\u{3000}\n", &[rr("dev")]),
            "main"
        );
    }
}
