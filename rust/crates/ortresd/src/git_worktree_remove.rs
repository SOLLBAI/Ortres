#![allow(dead_code)]

//! Pure git command builders, refusal messages and worktree list parsing for
//! `vcs.removeWorktree`, ported from `worktreeRemoval.ts` and
//! `GitVcsDriverCore.ts`.

/// `refuse(...)`'s `command`.
pub const REMOVE_COMMAND: &str = "git worktree remove";
/// `removeWorktree`'s detail when git exits non-zero.
pub const REMOVE_FAILED_DETAIL: &str = "git worktree remove failed";
pub const PRUNE_FAILED_DETAIL: &str = "git worktree prune failed";
pub const SUBMODULES_DETAIL: &str =
    "fatal: working trees containing submodules cannot be moved or removed";

/// The normal removal: `["-c", "status.showUntrackedFiles=normal", "worktree", "remove", ("--force"), "--", path]`.
pub fn remove_args(worktree_path: &str, force: bool) -> Vec<String> {
    let mut args = vec![
        "-c".to_string(),
        "status.showUntrackedFiles=normal".to_string(),
        "worktree".to_string(),
        "remove".to_string(),
    ];
    if force {
        args.push("--force".to_string());
    }
    args.push("--".to_string());
    args.push(worktree_path.to_string());
    args
}

/// The last step after the folder is moved aside: `["worktree", "remove", "--force", "--force", "--", path]`.
pub fn final_remove_args(worktree_path: &str) -> Vec<String> {
    vec![
        "worktree".to_string(),
        "remove".to_string(),
        "--force".to_string(),
        "--force".to_string(),
        "--".to_string(),
        worktree_path.to_string(),
    ]
}

/// `["rev-parse", "--absolute-git-dir"]` (run in the worktree).
pub fn absolute_git_dir_args() -> Vec<String> {
    vec!["rev-parse".to_string(), "--absolute-git-dir".to_string()]
}

/// `["rev-parse", "--git-common-dir"]` (run in cwd).
pub fn git_common_dir_args() -> Vec<String> {
    vec!["rev-parse".to_string(), "--git-common-dir".to_string()]
}

/// `["ls-files", "--stage", "-z"]`, run with `GIT_DIR=<worktree>/.git` and `GIT_WORK_TREE=<worktree>`.
pub fn ls_files_args() -> Vec<String> {
    vec![
        "ls-files".to_string(),
        "--stage".to_string(),
        "-z".to_string(),
    ]
}

/// `["-c", "status.showUntrackedFiles=normal", "status", "--porcelain", "--ignore-submodules=none"]`.
pub fn status_args() -> Vec<String> {
    vec![
        "-c".to_string(),
        "status.showUntrackedFiles=normal".to_string(),
        "status".to_string(),
        "--porcelain".to_string(),
        "--ignore-submodules=none".to_string(),
    ]
}

/// `["worktree", "prune"]`.
pub fn prune_args() -> Vec<String> {
    vec!["worktree".to_string(), "prune".to_string()]
}

/// `deleteLocalBranch`: `["branch", "-D" if force else "-d", "--", ref_name]`.
pub fn delete_branch_args(ref_name: &str, force: bool) -> Vec<String> {
    vec![
        "branch".to_string(),
        if force { "-D" } else { "-d" }.to_string(),
        "--".to_string(),
        ref_name.to_string(),
    ]
}

/// Paths of gitlink (submodule) entries in `ls-files --stage -z` output.
pub fn gitlink_paths(ls_files_stdout: &str) -> Vec<String> {
    ls_files_stdout
        .split('\0')
        .filter(|entry| entry.starts_with("160000 "))
        .map(|entry| match entry.find('\t') {
            Some(index) => &entry[index + 1..],
            None => entry,
        })
        .map(str::to_string)
        .collect()
}

/// `refuse(...)` details, worded as Git prints them.
pub fn not_a_worktree_detail(worktree_path: &str) -> String {
    format!("fatal: '{worktree_path}' is not a working tree")
}

fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{0009}'..='\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

pub fn locked_detail(lock_file_text: Option<&str>) -> String {
    let reason = lock_file_text.unwrap_or("").trim_matches(is_js_whitespace);
    if reason.is_empty() {
        "fatal: cannot remove a locked working tree;\nuse 'remove -f -f' to override or unlock first"
            .to_string()
    } else {
        format!(
            "fatal: cannot remove a locked working tree, lock reason: {reason}\nuse 'remove -f -f' to override or unlock first"
        )
    }
}

pub fn lock_unreadable_detail(worktree_path: &str) -> String {
    format!("fatal: cannot inspect the lock of '{worktree_path}'")
}

pub fn modified_detail(worktree_path: &str) -> String {
    format!(
        "fatal: '{worktree_path}' contains modified or untracked files, use --force to delete it"
    )
}

pub fn busy_detail(worktree_path: &str) -> String {
    format!("fatal: cannot remove '{worktree_path}' while a program is using it")
}

pub fn delete_failed_detail(trash_path: &str) -> String {
    format!("fatal: failed to delete '{trash_path}'")
}

pub fn replace_failed_detail(git_file: &str) -> String {
    format!("fatal: failed to replace '{git_file}'")
}

/// The `.git` file text written for an annexed worktree: `"gitdir: <admin dir>\n"`.
pub fn gitdir_file_text(admin_dir: &str) -> String {
    format!("gitdir: {admin_dir}\n")
}

/// `"<base name>.trash-<6 lowercase hex digits>"`; `random` is in `0..=0xffffff` (Node's `Random.nextIntBetween(0, 0xffffff)` includes both ends).
pub fn trash_name(base_name: &str, random: u32) -> String {
    format!("{base_name}.trash-{random:06x}")
}

/// `alreadyGone`: true when Node treats the failed removal as done (then runs `prune_args`).
pub fn already_gone(missing_worktree_stderr: bool, target_exists: bool) -> bool {
    missing_worktree_stderr && !target_exists
}

/// `executeWorktreeList` argv: `["worktree", "list", "--porcelain", "-z"]`.
pub fn worktree_list_args() -> Vec<String> {
    vec![
        "worktree".to_string(),
        "list".to_string(),
        "--porcelain".to_string(),
        "-z".to_string(),
    ]
}

/// The fallback (when that exits non-zero) is the same without `"-z"`.
pub fn worktree_list_fallback_args() -> Vec<String> {
    vec![
        "worktree".to_string(),
        "list".to_string(),
        "--porcelain".to_string(),
    ]
}

/// The fallback's stdout with every `'\n'` replaced by `'\0'`.
pub fn normalize_fallback_list(stdout: &str) -> String {
    stdout.replace('\n', "\0")
}

/// `listWorktreePaths` before `path.resolve`: the `worktree ` value of each record that is not `prunable`.
pub fn listed_worktree_paths(stdout: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for record in stdout.split("\0\0") {
        let fields: Vec<&str> = record.split('\0').collect();
        if fields.iter().any(|field| field.starts_with("prunable")) {
            continue;
        }
        if let Some(worktree) = fields.iter().find(|field| field.starts_with("worktree ")) {
            paths.push(worktree["worktree ".len()..].to_string());
        }
    }
    paths
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[test]
    fn builds_the_normal_removal_arguments() {
        assert_eq!(
            remove_args("/w/repo/feature", false),
            strings(&[
                "-c",
                "status.showUntrackedFiles=normal",
                "worktree",
                "remove",
                "--",
                "/w/repo/feature",
            ])
        );
        assert_eq!(
            remove_args("/w/repo/feature", true),
            strings(&[
                "-c",
                "status.showUntrackedFiles=normal",
                "worktree",
                "remove",
                "--force",
                "--",
                "/w/repo/feature",
            ])
        );
    }

    #[test]
    fn builds_the_final_removal_arguments() {
        assert_eq!(
            final_remove_args("C:\\w\\f"),
            strings(&["worktree", "remove", "--force", "--force", "--", "C:\\w\\f",])
        );
    }

    #[test]
    fn extracts_gitlink_paths() {
        assert_eq!(
            gitlink_paths(
                "100644 aaa 0\tsrc/a.rs\x00160000 bbb 0\tvendor/lib\x00160000 ccc 0\tdeps/two words\0"
            ),
            strings(&["vendor/lib", "deps/two words"])
        );
        assert_eq!(gitlink_paths(""), Vec::<String>::new());
        assert_eq!(gitlink_paths("160000 noTab"), strings(&["160000 noTab"]));
    }

    #[test]
    fn words_locked_refusals_like_git() {
        let without_reason = "fatal: cannot remove a locked working tree;\nuse 'remove -f -f' to override or unlock first";
        assert_eq!(locked_detail(None), without_reason);
        assert_eq!(locked_detail(Some("  \n")), without_reason);
        assert_eq!(
            locked_detail(Some("in use by t3-create-1\n")),
            "fatal: cannot remove a locked working tree, lock reason: in use by t3-create-1\nuse 'remove -f -f' to override or unlock first"
        );
    }

    #[test]
    fn words_worktree_refusals_like_git() {
        assert_eq!(
            not_a_worktree_detail("/w/x"),
            "fatal: '/w/x' is not a working tree"
        );
        assert_eq!(
            modified_detail("/w/x"),
            "fatal: '/w/x' contains modified or untracked files, use --force to delete it"
        );
        assert_eq!(
            busy_detail("/w/x"),
            "fatal: cannot remove '/w/x' while a program is using it"
        );
        assert_eq!(
            lock_unreadable_detail("/w/x"),
            "fatal: cannot inspect the lock of '/w/x'"
        );
        assert_eq!(
            delete_failed_detail("/w/x.trash-0000ab"),
            "fatal: failed to delete '/w/x.trash-0000ab'"
        );
        assert_eq!(
            replace_failed_detail("/w/x/.git"),
            "fatal: failed to replace '/w/x/.git'"
        );
    }

    #[test]
    fn builds_trash_names() {
        assert_eq!(
            trash_name("feature-1a2b", 0xab),
            "feature-1a2b.trash-0000ab"
        );
        assert_eq!(trash_name("x", 0xfffffe), "x.trash-fffffe");
        assert_eq!(trash_name("x", 0xffffff), "x.trash-ffffff");
    }

    #[test]
    fn writes_the_annexed_git_file_text() {
        assert_eq!(
            gitdir_file_text("/repo/.git/worktrees/x"),
            "gitdir: /repo/.git/worktrees/x\n"
        );
    }

    #[test]
    fn treats_missing_worktree_failures_as_already_gone() {
        assert!(already_gone(true, false));
        assert!(!already_gone(true, true));
        assert!(!already_gone(false, false));
    }

    #[test]
    fn builds_branch_delete_arguments() {
        assert_eq!(
            delete_branch_args("feature", false),
            strings(&["branch", "-d", "--", "feature"])
        );
        assert_eq!(
            delete_branch_args("feature", true),
            strings(&["branch", "-D", "--", "feature"])
        );
    }

    #[test]
    fn lists_worktree_paths_and_skips_prunable_records() {
        let stdout = "worktree /repo\0HEAD abc\0branch refs/heads/main\0\0worktree /w/gone\0HEAD def\0detached\0prunable gitdir file points to non-existent location\0\0worktree /w/feature\0HEAD 123\0branch refs/heads/feature\0\0";
        assert_eq!(
            listed_worktree_paths(stdout),
            strings(&["/repo", "/w/feature"])
        );
    }

    #[test]
    fn normalizes_fallback_worktree_list_output() {
        let normalized = normalize_fallback_list("worktree /repo\nHEAD abc\n\nworktree /w\n");
        assert_eq!(normalized, "worktree /repo\0HEAD abc\0\0worktree /w\0");
        assert_eq!(
            listed_worktree_paths(&normalized),
            strings(&["/repo", "/w"])
        );
    }

    #[test]
    fn builds_list_status_prune_and_git_dir_arguments() {
        assert_eq!(
            worktree_list_args(),
            strings(&["worktree", "list", "--porcelain", "-z"])
        );
        assert_eq!(
            worktree_list_fallback_args(),
            strings(&["worktree", "list", "--porcelain"])
        );
        assert_eq!(
            status_args(),
            strings(&[
                "-c",
                "status.showUntrackedFiles=normal",
                "status",
                "--porcelain",
                "--ignore-submodules=none",
            ])
        );
        assert_eq!(ls_files_args(), strings(&["ls-files", "--stage", "-z"]));
        assert_eq!(prune_args(), strings(&["worktree", "prune"]));
        assert_eq!(
            absolute_git_dir_args(),
            strings(&["rev-parse", "--absolute-git-dir"])
        );
        assert_eq!(
            git_common_dir_args(),
            strings(&["rev-parse", "--git-common-dir"])
        );
    }

    #[test]
    fn exposes_the_git_refusal_constants() {
        assert_eq!(REMOVE_COMMAND, "git worktree remove");
        assert_eq!(REMOVE_FAILED_DETAIL, "git worktree remove failed");
        assert_eq!(PRUNE_FAILED_DETAIL, "git worktree prune failed");
        assert_eq!(
            SUBMODULES_DETAIL,
            "fatal: working trees containing submodules cannot be moved or removed"
        );
    }
}
