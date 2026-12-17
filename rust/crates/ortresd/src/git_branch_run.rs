#![allow(dead_code)]

use std::time::Duration;

use crate::git_command_error::{context_error, option_like_ref_error};
use crate::git_execute::{GitFailure, GitRun, execute_git, retry_while_config_locked};
use crate::git_switch_ref::is_option_like_ref_name;
use crate::git_worktree_add::{create_branch_args, resolve_start_args, track_args};
use crate::git_worktree_remove::{PRUNE_FAILED_DETAIL, delete_branch_args, prune_args};

/// `createBranchAt`. `Ok(())` also when only the tracking step failed (Node logs that and goes on).
pub async fn create_branch_at(
    git: &str,
    operation: &str,
    cwd: &str,
    branch: &str,
    start_point: &str,
    fallback_error_detail: &str,
) -> Result<(), GitFailure> {
    let mut create_run = GitRun::new(operation, cwd, create_branch_args(branch, start_point));
    create_run.fallback_error_detail = Some(fallback_error_detail);
    execute_git(git, &create_run).await?;

    let resolve_operation = format!("{operation}.resolveStartPoint");
    let resolve_args = resolve_start_args(start_point);
    let mut resolve_run = GitRun::new(&resolve_operation, cwd, resolve_args.clone());
    resolve_run.allow_non_zero_exit = true;
    let resolved = match execute_git(git, &resolve_run).await {
        Ok(result) => result,
        Err(GitFailure::Error(error)) => return Err(GitFailure::Error(error)),
        Err(GitFailure::HandBack) => {
            return Err(GitFailure::Error(context_error(
                &resolve_operation,
                cwd,
                &resolve_args,
                "Failed to spawn Git process.",
            )));
        }
    };

    let resolve_exit_code = resolved.exit_code.unwrap_or(-1);
    if let Some(args) = track_args(branch, resolve_exit_code, &resolved.stdout) {
        let track_operation = format!("{operation}.track");
        let _ = retry_while_config_locked(|| {
            let args = args.clone();
            let track_operation = track_operation.clone();
            async move { execute_git(git, &GitRun::new(&track_operation, cwd, args)).await }
        })
        .await;
    }
    Ok(())
}

/// `createBranch`: the option-like check on `start_point`, then
/// `create_branch_at(git, "GitVcsDriver.createBranch", cwd, branch, start_point, "git branch create failed")`.
pub async fn create_branch(
    git: &str,
    cwd: &str,
    branch: &str,
    start_point: &str,
) -> Result<(), GitFailure> {
    if is_option_like_ref_name(start_point) {
        return Err(GitFailure::Error(option_like_ref_error(
            "GitVcsDriver.createBranch",
            cwd,
        )));
    }
    create_branch_at(
        git,
        "GitVcsDriver.createBranch",
        cwd,
        branch,
        start_point,
        "git branch create failed",
    )
    .await
}

/// `deleteLocalBranch`.
pub async fn delete_local_branch(
    git: &str,
    cwd: &str,
    ref_name: &str,
    force: bool,
) -> Result<(), GitFailure> {
    let mut run = GitRun::new(
        "GitVcsDriver.deleteLocalBranch",
        cwd,
        delete_branch_args(ref_name, force),
    );
    run.timeout = Some(Duration::from_secs(10));
    run.fallback_error_detail = Some("git branch delete failed");
    execute_git(git, &run).await?;
    Ok(())
}

/// `pruneWorktrees`.
pub async fn prune_worktrees(git: &str, cwd: &str) -> Result<(), GitFailure> {
    let mut run = GitRun::new("GitVcsDriver.pruneWorktrees", cwd, prune_args());
    run.timeout = Some(Duration::from_secs(15));
    run.fallback_error_detail = Some(PRUNE_FAILED_DETAIL);
    execute_git(git, &run).await?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};
    use std::path::Path;
    use std::process::Command;

    fn run_git(cwd: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    }

    fn git_output(cwd: &Path, args: &[&str]) -> (bool, String) {
        let output = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("run git");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
        )
    }

    fn setup() -> (tempfile::TempDir, String, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let up = dir.path().join("up");
        let repo = dir.path().join("r");
        std::fs::create_dir(&up).expect("create up");
        run_git(&up, &["init", "-q", "-b", "main"]);
        run_git(&up, &["config", "user.name", "T"]);
        run_git(&up, &["config", "user.email", "t@example.test"]);
        run_git(&up, &["config", "commit.gpgsign", "false"]);
        std::fs::write(up.join("a.txt"), "a\n").expect("write a.txt");
        run_git(&up, &["add", "."]);
        run_git(&up, &["commit", "-q", "-m", "init"]);
        run_git(&up, &["branch", "topic"]);

        let up_text = up.to_string_lossy().into_owned();
        run_git(dir.path(), &["clone", "-q", &up_text, "r"]);
        run_git(&repo, &["config", "user.name", "T"]);
        run_git(&repo, &["config", "user.email", "t@example.test"]);
        run_git(&repo, &["config", "commit.gpgsign", "false"]);
        let cwd = repo.to_string_lossy().into_owned();
        (dir, cwd, up_text)
    }

    fn failure_value(result: Result<(), GitFailure>) -> Value {
        match result.expect_err("expected GitFailure") {
            GitFailure::Error(value) => value,
            GitFailure::HandBack => Value::Null,
        }
    }

    fn expect_exit_error(result: Result<(), GitFailure>) -> Value {
        let mut value = failure_value(result);
        let map = value.as_object_mut().expect("GitCommandError is an object");
        let stderr_length = map
            .remove("stderrLength")
            .expect("exit errors include stderrLength");
        assert!(
            stderr_length.as_u64().is_some_and(|length| length > 0),
            "stderrLength must be greater than 0"
        );
        value
    }

    #[tokio::test]
    async fn creates_branches_and_deletes_and_prunes() {
        let (dir, cwd, _up) = setup();
        let repo = Path::new(&cwd);

        create_branch("git", &cwd, "t1", "origin/topic")
            .await
            .expect("create t1");
        let (ok, stdout) = git_output(repo, &["rev-parse", "--abbrev-ref", "t1@{upstream}"]);
        assert!(ok);
        assert_eq!(stdout.trim(), "origin/topic");

        create_branch("git", &cwd, "t2", "main")
            .await
            .expect("create t2");
        let (ok, _) = git_output(repo, &["rev-parse", "--abbrev-ref", "t2@{upstream}"]);
        assert!(!ok);

        assert_eq!(
            expect_exit_error(create_branch("git", &cwd, "t2", "main").await),
            json!({
                "_tag": "GitCommandError",
                "operation": "GitVcsDriver.createBranch",
                "command": "git",
                "cwd": cwd,
                "argumentCount": 5,
                "exitCode": 128,
                "stdoutLength": 0,
                "reason": "branch_already_exists",
                "detail": "git branch create failed"
            })
        );

        assert_eq!(
            failure_value(create_branch("git", &cwd, "t3", "-x").await),
            json!({
                "_tag": "GitCommandError",
                "operation": "GitVcsDriver.createBranch",
                "command": "git",
                "cwd": cwd,
                "detail": "Ref names cannot start with '-'."
            })
        );

        assert_eq!(
            expect_exit_error(create_branch("git", &cwd, "t4", "nope").await),
            json!({
                "_tag": "GitCommandError",
                "operation": "GitVcsDriver.createBranch",
                "command": "git",
                "cwd": cwd,
                "argumentCount": 5,
                "exitCode": 128,
                "stdoutLength": 0,
                "reason": "ref_not_found",
                "detail": "git branch create failed"
            })
        );

        run_git(repo, &["checkout", "-q", "t2"]);
        std::fs::write(repo.join("n.txt"), "n\n").expect("write n.txt");
        run_git(repo, &["add", "."]);
        run_git(repo, &["commit", "-q", "-m", "n"]);
        run_git(repo, &["checkout", "-q", "main"]);

        assert_eq!(
            expect_exit_error(delete_local_branch("git", &cwd, "t2", false).await),
            json!({
                "_tag": "GitCommandError",
                "operation": "GitVcsDriver.deleteLocalBranch",
                "command": "git",
                "cwd": cwd,
                "argumentCount": 4,
                "exitCode": 1,
                "stdoutLength": 0,
                "detail": "git branch delete failed"
            })
        );

        delete_local_branch("git", &cwd, "t2", true)
            .await
            .expect("delete t2");
        let (ok, _) = git_output(repo, &["rev-parse", "--verify", "refs/heads/t2"]);
        assert!(!ok);

        assert_eq!(
            expect_exit_error(delete_local_branch("git", &cwd, "gone", false).await),
            json!({
                "_tag": "GitCommandError",
                "operation": "GitVcsDriver.deleteLocalBranch",
                "command": "git",
                "cwd": cwd,
                "argumentCount": 4,
                "exitCode": 1,
                "stdoutLength": 0,
                "detail": "git branch delete failed"
            })
        );

        let wt = dir.path().join("wt");
        let wt_text = wt.to_string_lossy().into_owned();
        run_git(repo, &["worktree", "add", "-q", &wt_text, "-b", "wtb"]);
        std::fs::remove_dir_all(&wt).expect("remove wt");
        let (ok, list) = git_output(repo, &["worktree", "list", "--porcelain"]);
        assert!(ok);
        assert!(list.contains("prunable"));
        prune_worktrees("git", &cwd).await.expect("prune");
        let (ok, list) = git_output(repo, &["worktree", "list"]);
        assert!(ok);
        assert_eq!(list.lines().count(), 1);
    }
}
