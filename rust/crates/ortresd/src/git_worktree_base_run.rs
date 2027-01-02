#![allow(dead_code)]

//! The reads of a worktree's base and the branch rename of `GitVcsDriverCore.ts`, and
//! `currentBranch` of `GitWorkflowService.ts`.

use std::collections::HashSet;
use std::time::Duration;

use ortres_shared::js_text::js_trim;
use serde_json::Value;

use crate::git_command_error::{context_error, exit_error, plain_error, utf16_len};
use crate::git_execute::{GitFailure, GitResult, GitRun, execute_git};
use crate::git_failure_detail::{fetch_failure_detail, is_ref_lock_failure};
use crate::git_switch_ref::{parse_remote_names, parse_remote_ref_with_remote_names};
use crate::git_workflow_service::RemoteTrackingCommit;
use crate::list_refs::{default_branch_from_head_ref, trim_ascii};

const FETCH_REMOTE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// `STATUS_UPSTREAM_REFRESH_ENV`, with the `LANGUAGE` of the stable diagnostics.
const FETCH_ENV: [(&str, &str); 6] = [
    ("GCM_INTERACTIVE", "never"),
    ("GIT_ASKPASS", ""),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("SSH_ASKPASS", ""),
    ("SSH_ASKPASS_REQUIRE", "never"),
    ("LANGUAGE", "C"),
];

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// A run whose exit code is an answer.
async fn probe(
    git: &str,
    operation: &str,
    cwd: &str,
    args: &[&str],
    timeout: Option<Duration>,
) -> Result<GitResult, GitFailure> {
    let mut run = GitRun::new(operation, cwd, strings(args));
    run.allow_non_zero_exit = true;
    if let Some(timeout) = timeout {
        run.timeout = Some(timeout);
    }
    execute_git(git, &run).await
}

/// `GitWorkflowService.currentBranch`, for a folder already known to be a repository. `None` on a
/// detached HEAD.
pub async fn current_branch(git: &str, cwd: &str) -> Result<Option<String>, GitFailure> {
    const OPERATION: &str = "GitWorkflowService.currentBranch";
    let args = ["symbolic-ref", "--quiet", "HEAD"];
    let result = probe(git, OPERATION, cwd, &args, Some(Duration::from_secs(5))).await?;
    match result.exit_code {
        Some(0) => {
            let full = trim_ascii(&result.stdout);
            let branch = full.strip_prefix("refs/heads/").unwrap_or(full);
            Ok((!branch.is_empty()).then(|| branch.to_owned()))
        }
        Some(1) => Ok(None),
        exit_code => {
            let mut error = plain_error(OPERATION, "git symbolic-ref", cwd, "");
            if let Some(map) = error.as_object_mut() {
                map.retain(|key, _| key != "detail");
                map.insert("argumentCount".to_owned(), Value::from(args.len()));
                if let Some(exit_code) = exit_code {
                    map.insert("exitCode".to_owned(), Value::from(exit_code));
                }
                let stdout = utf16_len(&result.stdout);
                map.insert("stdoutLength".to_owned(), Value::from(stdout));
                let stderr = utf16_len(&result.stderr);
                map.insert("stderrLength".to_owned(), Value::from(stderr));
                let detail = "Failed to read the checked-out branch.";
                map.insert("detail".to_owned(), Value::from(detail));
            }
            Err(GitFailure::Error(error))
        }
    }
}

/// `resolveDefaultBranchName`. Unlike `symbolic-ref`, this fails when the remote deleted the
/// branch HEAD points at.
pub async fn resolve_default_branch_name(
    git: &str,
    cwd: &str,
    remote_name: &str,
) -> Result<Option<String>, GitFailure> {
    let head = format!("refs/remotes/{remote_name}/HEAD");
    let args = [
        "rev-parse",
        "--verify",
        "--quiet",
        "--symbolic-full-name",
        &head,
    ];
    let operation = "GitVcsDriver.resolveDefaultBranchName";
    let result = probe(git, operation, cwd, &args, None).await?;
    if result.exit_code != Some(0) {
        return Ok(None);
    }
    Ok(default_branch_from_head_ref(&result.stdout, remote_name))
}

/// Whether Git reads `name` as a branch a remote can serve: `<remote>/HEAD` is the remote's
/// default-branch pointer, and `HEAD~1`, `@{-1}` or `:/text` are no branch names at all.
fn is_branch_name(name: &str) -> bool {
    let is_refused = |character: char| character <= ' ' || "\x7f~^:?*[\\".contains(character);
    name != "HEAD"
        && !name.starts_with('-')
        && !name.contains(is_refused)
        && !name.contains("..")
        && !name.contains("@{")
}

/// `resolveWorktreeBaseRemote`: the remote and branch that serve `ref_name`.
pub async fn resolve_worktree_base_remote(
    git: &str,
    cwd: &str,
    ref_name: &str,
) -> Result<Option<(String, String)>, GitFailure> {
    let list = GitRun::new("GitVcsDriver.listRemoteNames", cwd, strings(&["remote"]));
    let names = parse_remote_names(&execute_git(git, &list).await?.stdout);
    // Upstream atoms read config even before the tracking ref has been fetched. Match the exact
    // local ref: for-each-ref also returns its descendants.
    let local = format!("refs/heads/{ref_name}");
    let args = strings(&[
        "for-each-ref",
        "--format=%(refname)\t%(upstream:remotename)\t%(upstream:remoteref)",
        &local,
    ]);
    let run = GitRun::new("GitVcsDriver.resolveWorktreeBaseRemote", cwd, args);
    let listed = execute_git(git, &run).await?;
    let local_branch = (listed.stdout.split('\n'))
        .map(|line| line.split('\t').collect::<Vec<_>>())
        .find(|fields| fields.first() == Some(&local.as_str()));
    let target = match local_branch {
        // A remote of "." tracks another local branch; it is not a remote name.
        Some(fields) => {
            let remote = fields.get(1).copied().unwrap_or_default();
            let merge = fields.get(2).copied().unwrap_or_default();
            (merge.strip_prefix("refs/heads/"))
                .filter(|_| names.iter().any(|name| name == remote))
                .map(|branch| (remote.to_owned(), branch.to_owned()))
        }
        None => parse_remote_ref_with_remote_names(ref_name, &names).map(|branch| {
            let full = trim_ascii(ref_name);
            (full[..full.len() - branch.len() - 1].to_owned(), branch)
        }),
    };
    let (remote, branch) = target.unwrap_or_else(|| ("origin".to_owned(), ref_name.to_owned()));
    Ok((names.contains(&remote) && is_branch_name(&branch)).then_some((remote, branch)))
}

/// `fetchRemote` with a `refName`: false when the remote has no such branch.
async fn fetch_remote(
    git: &str,
    cwd: &str,
    remote_name: &str,
    ref_name: &str,
) -> Result<bool, GitFailure> {
    const OPERATION: &str = "GitVcsDriver.fetchRemote";
    let names = [remote_name.to_owned()];
    let branch =
        parse_remote_ref_with_remote_names(ref_name, &names).unwrap_or_else(|| ref_name.to_owned());
    let refspec = format!("+refs/heads/{branch}:refs/remotes/{remote_name}/{branch}");
    let args = strings(&["fetch", "--quiet", "--no-tags", "--", remote_name, &refspec]);
    let mut run = GitRun::new(OPERATION, cwd, args.clone());
    run.env = (FETCH_ENV.iter())
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    run.timeout = Some(FETCH_REMOTE_TIMEOUT);
    run.allow_non_zero_exit = true;
    let mut result = execute_git(git, &run).await?;
    // Another fetch in the same repository can win the race for a remote-tracking ref. The loser
    // fails, but the ref is free again by the time a rerun needs it, so retry once.
    if result.exit_code != Some(0) && is_ref_lock_failure(&result.stderr) {
        result = execute_git(git, &run).await?;
    }
    if result.exit_code == Some(0) {
        return Ok(true);
    }
    let missing = format!("fatal: couldn't find remote ref refs/heads/{branch}");
    if result.stderr.lines().any(|line| line == missing) {
        return Ok(false);
    }
    let fallback = format!("git fetch {remote_name} failed");
    let mut error = exit_error(
        OPERATION,
        cwd,
        &args,
        result.exit_code,
        &result.stdout,
        &result.stderr,
        Some(fetch_failure_detail(&result.stderr).unwrap_or(&fallback)),
    );
    // Node gives this error no `reason`.
    if let Some(map) = error.as_object_mut() {
        map.retain(|key, _| key != "reason");
    }
    Err(GitFailure::Error(error))
}

/// `fetchWorktreeBaseCommit` without a `remote` of the caller's. `None` when no remote serves the
/// branch.
pub async fn fetch_worktree_base_commit(
    git: &str,
    cwd: &str,
    ref_name: &str,
) -> Result<Option<RemoteTrackingCommit>, GitFailure> {
    let Some((remote_name, branch_name)) = resolve_worktree_base_remote(git, cwd, ref_name).await?
    else {
        return Ok(None);
    };
    fetch_base_commit_of(git, cwd, &remote_name, &branch_name).await
}

/// `fetchWorktreeBaseCommit` of a `remote` that the caller resolved.
pub async fn fetch_base_commit_of(
    git: &str,
    cwd: &str,
    remote_name: &str,
    branch_name: &str,
) -> Result<Option<RemoteTrackingCommit>, GitFailure> {
    let remote_ref_name = format!("{remote_name}/{branch_name}");
    // A missing remote branch can leave a stale tracking ref; never resolve it.
    if !fetch_remote(git, cwd, remote_name, &remote_ref_name).await? {
        return Ok(None);
    }
    let commit = format!("refs/remotes/{remote_ref_name}^{{commit}}");
    let args = ["rev-parse", "--verify", "--quiet", &commit];
    let operation = "GitVcsDriver.fetchWorktreeBaseCommit";
    let resolved = probe(git, operation, cwd, &args, None).await?;
    Ok(
        (resolved.exit_code == Some(0)).then(|| RemoteTrackingCommit {
            commit_sha: js_trim(&resolved.stdout).to_owned(),
            remote_ref_name,
        }),
    )
}

/// `branchExists`.
async fn branch_exists(git: &str, cwd: &str, branch: &str) -> Result<bool, GitFailure> {
    let full = format!("refs/heads/{branch}");
    let args = ["show-ref", "--verify", "--quiet", &full];
    let timeout = Some(Duration::from_secs(5));
    let result = probe(git, "GitVcsDriver.branchExists", cwd, &args, timeout).await?;
    Ok(result.exit_code == Some(0))
}

/// `resolveAvailableBranchName`. The caller holds the repository's shared-config lock.
pub async fn available_branch_name(
    git: &str,
    cwd: &str,
    requested: &str,
) -> Result<String, GitFailure> {
    let args = strings(&["for-each-ref", "--format=%(refname:strip=2)", "refs/heads/"]);
    let mut run = GitRun::new("GitVcsDriver.resolveAvailableBranchName", cwd, args);
    run.max_output = 16 * 1024 * 1024;
    let listed = execute_git(git, &run).await?.stdout;
    // Case variants too: loose refs can live on case-insensitive filesystems.
    let branches: HashSet<String> = (listed.split('\n'))
        .filter(|name| !name.is_empty())
        .map(str::to_lowercase)
        .collect();
    let parents = |name: &str| -> Vec<String> {
        let ends = name.match_indices('/').map(|(end, _)| end);
        ends.map(|end| name[..end].to_owned()).collect()
    };
    let mut blocked = branches.clone();
    blocked.extend(branches.iter().flat_map(|branch| parents(branch)));
    let under_a_branch =
        (parents(requested).iter()).any(|name| branches.contains(&name.to_lowercase()));
    let desired = if under_a_branch {
        requested.replace('/', "-")
    } else {
        requested.to_owned()
    };
    if !blocked.contains(&desired.to_lowercase()) {
        return Ok(desired);
    }
    // Recurring tasks reuse one name on every run, so there is no fixed cap on the suffix.
    let mut suffix = 1;
    loop {
        let candidate = format!("{desired}-{suffix}");
        if !blocked.contains(&candidate.to_lowercase()) {
            return Ok(candidate);
        }
        suffix += 1;
    }
}

/// `renameBranch` with `exactName`. The caller holds the repository's shared-config lock.
pub async fn rename_branch_exactly(
    git: &str,
    cwd: &str,
    old_branch: &str,
    new_branch: &str,
) -> Result<(), GitFailure> {
    if old_branch == new_branch {
        return Ok(());
    }
    let args = strings(&["branch", "-m", "--", old_branch, new_branch]);
    let mut run = GitRun::new("GitVcsDriver.renameBranch", cwd, args);
    run.timeout = Some(Duration::from_secs(10));
    run.fallback_error_detail = Some("git branch rename failed");
    let Err(error) = execute_git(git, &run).await else {
        return Ok(());
    };
    // Git exits non-zero after moving the ref when it cannot rewrite the locked config.
    let old_exists = branch_exists(git, cwd, old_branch).await;
    let new_exists = branch_exists(git, cwd, new_branch).await;
    if matches!((old_exists, new_exists), (Ok(false), Ok(true))) {
        tracing::warn!(
            "GitVcsDriver.renameBranch: renamed the branch but could not move its config entries"
        );
        return Ok(());
    }
    Err(error)
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::project::project_service::test_fixture::{git, temp_directory};
    use pretty_assertions::assert_eq;

    /// A repository with one commit on `main`, and an empty bare one to push to.
    struct Fixture {
        _folders: (tempfile::TempDir, tempfile::TempDir),
        cwd: String,
        remote: String,
    }

    fn fixture() -> Fixture {
        let (cwd_folder, cwd) = temp_directory("git-base-");
        let (remote_folder, remote) = temp_directory("git-base-remote-");
        git(&cwd, &["init", "-b", "main"]);
        std::fs::write(format!("{cwd}/README.md"), "# test\n").unwrap();
        git(&cwd, &["add", "."]);
        git(&cwd, &["commit", "-m", "initial commit"]);
        git(&remote, &["init", "--bare"]);
        Fixture {
            _folders: (cwd_folder, remote_folder),
            cwd,
            remote,
        }
    }

    #[tokio::test]
    async fn picks_a_name_that_no_branch_blocks() {
        let Fixture { cwd, _folders, .. } = fixture();
        for branch in ["Fix", "t3-fix/child", "topic", "topic-1"] {
            git(&cwd, &["branch", branch]);
        }
        for (requested, free) in [
            ("new", "new"),
            ("fix", "fix-1"),
            ("t3-fix", "t3-fix-1"),
            ("fix/login", "fix-login"),
            ("topic", "topic-2"),
        ] {
            let name = available_branch_name("git", &cwd, requested).await;
            assert_eq!(name.unwrap(), free, "{requested}");
        }
    }

    #[tokio::test]
    async fn still_names_a_branch_after_one_hundred_earlier_runs_took_the_suffixes() {
        let Fixture { cwd, _folders, .. } = fixture();
        git(&cwd, &["branch", "t3/run-nightly-sync"]);
        for suffix in 1..=100 {
            git(&cwd, &["branch", &format!("t3/run-nightly-sync-{suffix}")]);
        }
        assert_eq!(
            available_branch_name("git", &cwd, "t3/run-nightly-sync")
                .await
                .unwrap(),
            "t3/run-nightly-sync-101"
        );
        git(&cwd, &["checkout", "-b", "t3/5d81e54a"]);
        rename_branch_exactly(
            "git",
            &cwd,
            "t3/5d81e54a",
            &available_branch_name("git", &cwd, "t3/run-nightly-sync")
                .await
                .unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(
            git(&cwd, &["branch", "--show-current"]),
            "t3/run-nightly-sync-101"
        );
    }

    fn tracking(commit_sha: &str, remote_ref_name: &str) -> Option<RemoteTrackingCommit> {
        Some(RemoteTrackingCommit {
            commit_sha: commit_sha.to_owned(),
            remote_ref_name: remote_ref_name.to_owned(),
        })
    }

    #[tokio::test]
    async fn reads_the_checked_out_branch_and_none_on_a_detached_head() {
        let Fixture { cwd, _folders, .. } = fixture();
        assert_eq!(
            current_branch("git", &cwd).await.unwrap(),
            Some("main".to_owned())
        );
        git(&cwd, &["checkout", "--detach"]);
        assert_eq!(current_branch("git", &cwd).await.unwrap(), None);
    }

    #[tokio::test]
    async fn does_not_report_a_default_branch_the_remote_deleted_after_the_clone() {
        let Fixture {
            cwd,
            remote,
            _folders,
        } = fixture();
        git(&cwd, &["branch", "-M", "development"]);
        git(&cwd, &["remote", "add", "origin", &remote]);
        git(&cwd, &["push", "origin", "development", "development:main"]);
        git(&cwd, &["remote", "set-head", "origin", "development"]);
        git(
            &remote,
            &["--git-dir=.", "symbolic-ref", "HEAD", "refs/heads/main"],
        );
        git(&cwd, &["push", "origin", "--delete", "development"]);
        git(&cwd, &["fetch", "--prune", "origin"]);

        let default_branch = resolve_default_branch_name("git", &cwd, "origin")
            .await
            .unwrap();
        assert!(default_branch.as_deref() != Some("development"));
        for ref_name in ["origin/HEAD", "HEAD~1", "main^", "@{-1}", "-", ":/fix"] {
            let target = resolve_worktree_base_remote("git", &cwd, ref_name).await;
            assert_eq!(target.unwrap(), None, "{ref_name}");
        }
        assert_eq!(
            resolve_worktree_base_remote("git", &cwd, "feature/a\u{a0}b")
                .await
                .unwrap(),
            Some(("origin".to_owned(), "feature/a\u{a0}b".to_owned()))
        );
    }

    #[tokio::test]
    async fn preserves_exact_custom_names_and_refuses_collisions_without_a_suffix() {
        let Fixture { cwd, _folders, .. } = fixture();
        git(&cwd, &["branch", "Julius/ABC-123"]);
        let failed = rename_branch_exactly("git", &cwd, "main", "Julius/ABC-123").await;
        assert!(failed.is_err());
        assert_eq!(git(&cwd, &["branch", "--show-current"]), "main");
        rename_branch_exactly("git", &cwd, "main", "Julius/ABC-124.v2")
            .await
            .unwrap();
        assert_eq!(
            git(&cwd, &["branch", "--show-current"]),
            "Julius/ABC-124.v2"
        );
    }

    #[tokio::test]
    async fn reports_a_rename_as_done_when_git_moved_the_ref_but_kept_the_config_locked() {
        let Fixture { cwd, _folders, .. } = fixture();
        git(&cwd, &["checkout", "-b", "t3/abcd1234"]);
        std::fs::write(format!("{cwd}/.git/config.lock"), "").unwrap();
        rename_branch_exactly("git", &cwd, "t3/abcd1234", "t3/fix-login")
            .await
            .unwrap();
        assert_eq!(git(&cwd, &["branch", "--show-current"]), "t3/fix-login");
    }

    #[tokio::test]
    async fn fetches_the_selected_worktree_base_for_changes() {
        let Fixture {
            cwd,
            remote: fork,
            _folders,
        } = fixture();
        let (_source_folder, source) = temp_directory("git-source-");
        git(&cwd, &["branch", "-M", "stable"]);
        git(&source, &["init", "--bare"]);
        git(&cwd, &["remote", "add", "origin", &fork]);
        git(&cwd, &["remote", "add", "upstream", &source]);
        git(&cwd, &["push", "origin", "stable"]);
        git(&cwd, &["push", "-u", "upstream", "stable:release"]);
        let local_head = git(&cwd, &["rev-parse", "HEAD"]);

        std::fs::write(format!("{cwd}/fork.txt"), "fork-only work\n").unwrap();
        git(&cwd, &["add", "fork.txt"]);
        git(&cwd, &["commit", "-m", "fork work"]);
        git(&cwd, &["push", "origin", "HEAD:refs/heads/release"]);
        git(&cwd, &["reset", "--hard", &local_head]);

        // Advance the source without updating this checkout's tracking refs.
        std::fs::write(format!("{cwd}/upstream.txt"), "upstream-only work\n").unwrap();
        git(&cwd, &["add", "upstream.txt"]);
        git(&cwd, &["commit", "-m", "source advance"]);
        let remote_head = git(&cwd, &["rev-parse", "HEAD"]);
        git(
            &source,
            &["--git-dir=.", "fetch", &cwd, "stable:refs/heads/release"],
        );
        git(&cwd, &["reset", "--hard", &local_head]);

        assert_eq!(
            fetch_worktree_base_commit("git", &cwd, "stable")
                .await
                .unwrap(),
            tracking(&remote_head, "upstream/release")
        );
        git(&cwd, &["update-ref", "-d", "refs/remotes/upstream/release"]);
        assert_eq!(
            fetch_worktree_base_commit("git", &cwd, "upstream/release")
                .await
                .unwrap(),
            tracking(&remote_head, "upstream/release")
        );
        git(&cwd, &["branch", "--unset-upstream", "stable"]);
        assert_eq!(
            fetch_worktree_base_commit("git", &cwd, "stable")
                .await
                .unwrap(),
            tracking(&local_head, "origin/stable")
        );
        assert_eq!(git(&cwd, &["rev-parse", "stable"]), local_head);
    }

    #[tokio::test]
    async fn does_not_use_a_deleted_remote_worktree_bases_stale_tracking_commit() {
        let Fixture {
            cwd,
            remote,
            _folders,
        } = fixture();
        git(&cwd, &["remote", "add", "origin", &remote]);
        git(&cwd, &["push", "-u", "origin", "main:release"]);
        git(
            &remote,
            &["--git-dir=.", "update-ref", "-d", "refs/heads/release"],
        );

        assert_eq!(
            git(&cwd, &["rev-parse", "refs/remotes/origin/release"]),
            git(&cwd, &["rev-parse", "HEAD"])
        );
        let fetched = fetch_worktree_base_commit("git", &cwd, "main").await;
        assert_eq!(fetched.unwrap(), None);
        git(&cwd, &["remote", "remove", "origin"]);
        let fetched = fetch_worktree_base_commit("git", &cwd, "main").await;
        assert_eq!(fetched.unwrap(), None);
    }

    #[tokio::test]
    async fn fetches_a_worktree_base_without_downloading_tags() {
        let Fixture {
            cwd,
            remote,
            _folders,
        } = fixture();
        git(&cwd, &["remote", "add", "origin", &remote]);
        git(&cwd, &["push", "-u", "origin", "main"]);
        let local_head = git(&cwd, &["rev-parse", "HEAD"]);
        git(&cwd, &["commit", "--allow-empty", "-m", "tagged release"]);
        let remote_head = git(&cwd, &["rev-parse", "HEAD"]);
        git(&cwd, &["tag", "v1"]);
        git(&cwd, &["push", "origin", "main", "v1"]);
        git(&cwd, &["tag", "-d", "v1"]);
        git(&cwd, &["reset", "--hard", &local_head]);
        git(&cwd, &["update-ref", "-d", "refs/remotes/origin/main"]);

        assert_eq!(
            fetch_worktree_base_commit("git", &cwd, "main")
                .await
                .unwrap(),
            tracking(&remote_head, "origin/main")
        );
        assert_eq!(git(&cwd, &["tag", "--list", "v1"]), "");
    }

    #[tokio::test]
    async fn fails_instead_of_falling_back_when_the_worktree_base_remote_is_unreachable() {
        let Fixture { cwd, _folders, .. } = fixture();
        let missing = format!("{cwd}/missing.git");
        git(&cwd, &["remote", "add", "origin", &missing]);
        let Err(GitFailure::Error(error)) = fetch_worktree_base_commit("git", &cwd, "main").await
        else {
            panic!("the fetch fails");
        };
        assert_eq!(error["_tag"], "GitCommandError");
    }
}
