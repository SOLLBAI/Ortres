#![allow(dead_code)]

use std::time::Duration;

use serde_json::{Value, json};

use crate::git_command_error::{context_error, exit_error, option_like_ref_error};
use crate::git_execute::{GitFailure, GitRun, execute_git, retry_while_config_locked};
use crate::git_failure_detail::checkout_failure_detail;
use crate::git_ref_run::create_ref;
use crate::git_switch_ref::{
    SwitchFacts, current_branch_args, local_exists_args, needs_remote_names, needs_tracking_lookup,
    parse_current_branch, parse_tracking_branch_by_upstream_ref, remote_exists_args,
    remote_names_args, switch_plan, tracked_branch_candidate, tracking_lookup_args,
};
use crate::git_worktree_run::{ConfigLock, NoConfigLock, when_locked};

const PROBE_TIMEOUT: Duration = Duration::from_millis(5_000);

fn handback_as_context_error(operation: &str, cwd: &str, args: &[String]) -> GitFailure {
    GitFailure::Error(context_error(
        operation,
        cwd,
        args,
        "Failed to spawn Git process.",
    ))
}

async fn run_probe(
    git: &str,
    operation: &str,
    cwd: &str,
    args: Vec<String>,
) -> Result<crate::git_execute::GitResult, GitFailure> {
    let mut run = GitRun::new(operation, cwd, args);
    run.timeout = Some(PROBE_TIMEOUT);
    run.allow_non_zero_exit = true;
    execute_git(git, &run).await
}

/// `switchRef`: `{"refName": <current branch or null>}` or the error.
pub async fn switch_ref(git: &str, cwd: &str, ref_name: &str) -> Result<Value, GitFailure> {
    switch_ref_locked(git, cwd, ref_name, &NoConfigLock, false).await
}

/// `switch_ref` with the repository's shared-config lock around the writes Node takes it for:
/// `trackRemote` (`git branch --set-upstream-to`), and the checkout when it writes an upstream
/// (`writesSharedConfig`). The tracking branch itself is created without it, as in Node.
/// `wrote_before`: an earlier write of the same request (the branch `createRef` made) means a
/// lock that is not given can no longer hand back; the write then runs without it.
pub async fn switch_ref_locked<L: ConfigLock>(
    git: &str,
    cwd: &str,
    ref_name: &str,
    lock: &L,
    wrote_before: bool,
) -> Result<Value, GitFailure> {
    let local_args = local_exists_args(ref_name);
    let remote_args = remote_exists_args(ref_name);
    let (local_result, remote_result) = tokio::join!(
        run_probe(
            git,
            "GitVcsDriver.switchRef.localInputExists",
            cwd,
            local_args,
        ),
        run_probe(git, "GitVcsDriver.switchRef.remoteExists", cwd, remote_args),
    );
    let local_input_exists = match local_result {
        Ok(result) => result.exit_code == Some(0),
        Err(failure) => return Err(failure),
    };
    let remote_exists = match remote_result {
        Ok(result) => result.exit_code == Some(0),
        Err(failure) => return Err(failure),
    };

    let mut local_tracking_branch = None;
    if needs_tracking_lookup(local_input_exists, remote_exists) {
        let result = run_probe(
            git,
            "GitVcsDriver.switchRef.localTrackingBranch",
            cwd,
            tracking_lookup_args(),
        )
        .await?;
        if result.exit_code == Some(0) {
            local_tracking_branch = parse_tracking_branch_by_upstream_ref(
                &result.stdout,
                &format!("refs/remotes/{ref_name}"),
            );
        }
    }

    let mut tracked_candidate = None;
    if needs_remote_names(
        local_input_exists,
        remote_exists,
        local_tracking_branch.as_deref(),
    ) {
        let result = run_probe(
            git,
            "GitVcsDriver.switchRef.remoteNames",
            cwd,
            remote_names_args(),
        )
        .await?;
        tracked_candidate = if result.exit_code == Some(0) {
            tracked_branch_candidate(ref_name, Some(&result.stdout))
        } else {
            tracked_branch_candidate(ref_name, None)
        };
    }

    let candidate_exists = match tracked_candidate.as_deref() {
        Some(candidate) => {
            let result = run_probe(
                git,
                "GitVcsDriver.switchRef.localTrackedBranchTargetExists",
                cwd,
                local_exists_args(candidate),
            )
            .await?;
            result.exit_code == Some(0)
        }
        None => false,
    };

    let facts = SwitchFacts {
        local_input_exists,
        remote_exists,
        local_tracking_branch,
        tracked_branch_candidate: tracked_candidate,
        candidate_exists,
    };
    let plan = match switch_plan(ref_name, &facts) {
        Ok(plan) => plan,
        Err(_) => {
            return Err(GitFailure::Error(option_like_ref_error(
                "GitVcsDriver.switchRef",
                cwd,
            )));
        }
    };

    let mut wrote = wrote_before;
    if let Some(steps) = plan.tracking_branch.clone() {
        let mut create_run = GitRun::new(
            "GitVcsDriver.switchRef.createTrackingBranch",
            cwd,
            steps.create.clone(),
        );
        create_run.fallback_error_detail = Some("git branch create failed");
        match execute_git(git, &create_run).await {
            Ok(_) => wrote = true,
            Err(failure) => return Err(failure),
        }

        let set_upstream_args = steps.set_upstream.clone();
        let track_result = when_locked(
            lock,
            retry_while_config_locked(|| {
                let args = set_upstream_args.clone();
                async move {
                    execute_git(
                        git,
                        &GitRun::new("GitVcsDriver.switchRef.trackRemote", cwd, args),
                    )
                    .await
                }
            }),
        )
        .await
        // The branch made above is taken back.
        .unwrap_or(Err(GitFailure::Deferred));
        if let Err(error) = track_result {
            let undo_args = steps.undo.clone();
            let mut undo_run = GitRun::new(
                "GitVcsDriver.switchRef.removeUntrackedBranch",
                cwd,
                undo_args.clone(),
            );
            undo_run.allow_non_zero_exit = true;
            match execute_git(git, &undo_run).await {
                Ok(_) => {}
                Err(GitFailure::Error(undo_error)) => return Err(GitFailure::Error(undo_error)),
                Err(GitFailure::Deferred) => {
                    return Err(handback_as_context_error(
                        "GitVcsDriver.switchRef.removeUntrackedBranch",
                        cwd,
                        &undo_args,
                    ));
                }
            }
            return Err(match error {
                GitFailure::Error(error) => GitFailure::Error(error),
                GitFailure::Deferred => handback_as_context_error(
                    "GitVcsDriver.switchRef.trackRemote",
                    cwd,
                    &steps.set_upstream,
                ),
            });
        }
    }

    let mut checkout_run = GitRun::new(
        "GitVcsDriver.switchRef.checkout",
        cwd,
        plan.checkout.clone(),
    );
    checkout_run.timeout = None;
    checkout_run.allow_non_zero_exit = true;
    // Held across the checkout itself, as Node's `writesSharedConfig` does.
    let checkout_guard = if plan.writes_shared_config {
        let guard = lock.hold().await;
        if guard.is_none() {
            if !wrote {
                return Err(GitFailure::Deferred);
            }
            if lock.required() {
                return Err(handback_as_context_error(
                    "GitVcsDriver.switchRef.checkout",
                    cwd,
                    &plan.checkout,
                ));
            }
        }
        guard
    } else {
        None
    };
    let checkout_result = execute_git(git, &checkout_run).await;
    if let Some(guard) = checkout_guard {
        lock.release(guard).await;
    }
    let checkout_result = match checkout_result {
        Ok(result) => result,
        Err(GitFailure::Error(error)) => return Err(GitFailure::Error(error)),
        Err(GitFailure::Deferred) => {
            if wrote {
                return Err(handback_as_context_error(
                    "GitVcsDriver.switchRef.checkout",
                    cwd,
                    &plan.checkout,
                ));
            }
            return Err(GitFailure::Deferred);
        }
    };
    if checkout_result.exit_code != Some(0) {
        let detail = checkout_failure_detail(&checkout_result.stderr);
        return Err(GitFailure::Error(exit_error(
            "GitVcsDriver.switchRef.checkout",
            cwd,
            &plan.checkout,
            checkout_result.exit_code,
            &checkout_result.stdout,
            &checkout_result.stderr,
            Some(detail),
        )));
    }

    let current_branch_args = current_branch_args();
    let current_branch = match execute_git(
        git,
        &GitRun::new(
            "GitVcsDriver.switchRef.currentBranch",
            cwd,
            current_branch_args.clone(),
        ),
    )
    .await
    {
        Ok(result) => result,
        Err(GitFailure::Error(error)) => return Err(GitFailure::Error(error)),
        Err(GitFailure::Deferred) => {
            return Err(handback_as_context_error(
                "GitVcsDriver.switchRef.currentBranch",
                cwd,
                &current_branch_args,
            ));
        }
    };
    Ok(json!({ "refName": parse_current_branch(&current_branch.stdout) }))
}

/// `createRef` with `switchRef: true`: `create_ref`, then `switch_ref`, then `{"refName": ref_name}`.
pub async fn create_and_switch_ref(
    git: &str,
    cwd: &str,
    ref_name: &str,
    start_point: Option<&str>,
) -> Result<Value, GitFailure> {
    create_and_switch_ref_locked(git, cwd, ref_name, start_point, &NoConfigLock).await
}

/// `create_and_switch_ref` with the shared-config lock: `git branch` waits for it (a lock not
/// given hands back before anything was written), then `switch_ref_locked`.
pub async fn create_and_switch_ref_locked<L: ConfigLock>(
    git: &str,
    cwd: &str,
    ref_name: &str,
    start_point: Option<&str>,
    lock: &L,
) -> Result<Value, GitFailure> {
    let guard = lock.hold().await.ok_or(GitFailure::Deferred)?;
    let created = create_ref(git, cwd, ref_name, start_point).await;
    lock.release(guard).await;
    created?;
    match switch_ref_locked(git, cwd, ref_name, lock, true).await {
        Ok(_) => Ok(json!({ "refName": ref_name })),
        Err(GitFailure::Error(error)) => Err(GitFailure::Error(error)),
        Err(GitFailure::Deferred) => Err(handback_as_context_error(
            "GitVcsDriver.switchRef",
            cwd,
            &[],
        )),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;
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

    fn git_output(cwd: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?} failed");
        String::from_utf8(output.stdout).expect("utf-8 git output")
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
        run_git(&repo, &["branch", "feature"]);
        let cwd = repo.to_string_lossy().into_owned();
        (dir, cwd, up_text)
    }

    fn failure_value(result: Result<Value, GitFailure>) -> Value {
        match result.expect_err("expected GitFailure") {
            GitFailure::Error(value) => value,
            GitFailure::Deferred => Value::Null,
        }
    }

    fn without_stderr_length(error: &Value) -> String {
        let Some(object) = error.as_object() else {
            return String::new();
        };
        let mut copy = serde_json::Map::new();
        for (key, value) in object {
            if key != "stderrLength" {
                copy.insert(key.clone(), value.clone());
            }
        }
        serde_json::to_string(&Value::Object(copy)).expect("serialize error")
    }

    fn assert_exit_error(result: Result<Value, GitFailure>, expected: Value) {
        let error = failure_value(result);
        let stderr_length = error.get("stderrLength").and_then(Value::as_u64);
        assert!(
            stderr_length.is_some_and(|length| length > 0),
            "stderrLength should be a positive number, got {error}"
        );
        assert_eq!(
            without_stderr_length(&error),
            serde_json::to_string(&expected).expect("serialize expected")
        );
    }

    #[tokio::test]
    async fn switches_refs_creates_a_tracking_branch_and_reports_errors() {
        let (_dir, cwd, up) = setup();
        let repo = Path::new(&cwd);
        let up_path = Path::new(&up);
        let cwd_json = json!(cwd);

        assert_eq!(
            switch_ref("git", &cwd, "feature").await.expect("feature"),
            json!({"refName": "feature"})
        );

        assert_eq!(
            switch_ref("git", &cwd, "origin/topic")
                .await
                .expect("origin/topic"),
            json!({"refName": "topic"})
        );
        assert_eq!(
            git_output(repo, &["rev-parse", "--abbrev-ref", "topic@{upstream}"]).trim(),
            "origin/topic"
        );

        assert_eq!(
            switch_ref("git", &cwd, "main").await.expect("main"),
            json!({"refName": "main"})
        );

        assert_eq!(
            switch_ref("git", &cwd, "origin/topic")
                .await
                .expect("origin/topic again"),
            json!({"refName": "topic"})
        );

        assert_exit_error(
            switch_ref("git", &cwd, "nope").await,
            json!({
                "_tag": "GitCommandError",
                "operation": "GitVcsDriver.switchRef.checkout",
                "command": "git",
                "cwd": cwd_json,
                "argumentCount": 3,
                "exitCode": 128,
                "stdoutLength": 0,
                "reason": "ref_not_found",
                "detail": "git checkout failed"
            }),
        );

        let error = failure_value(switch_ref("git", &cwd, "-x").await);
        assert_eq!(
            serde_json::to_string(&error).expect("serialize error"),
            serde_json::to_string(&json!({
                "_tag": "GitCommandError",
                "operation": "GitVcsDriver.switchRef",
                "command": "git",
                "cwd": cwd_json,
                "detail": "Ref names cannot start with '-'."
            }))
            .expect("serialize expected")
        );

        run_git(repo, &["checkout", "-q", "main"]);
        run_git(up_path, &["checkout", "-q", "topic"]);
        std::fs::write(up_path.join("a.txt"), "topic\n").expect("write topic a.txt");
        run_git(up_path, &["commit", "-qam", "t"]);
        run_git(up_path, &["checkout", "-q", "main"]);
        run_git(repo, &["fetch", "-q"]);
        run_git(repo, &["branch", "-D", "topic"]);
        std::fs::write(repo.join("a.txt"), "dirty\n").expect("write dirty a.txt");

        assert_exit_error(
            switch_ref("git", &cwd, "origin/topic").await,
            json!({
                "_tag": "GitCommandError",
                "operation": "GitVcsDriver.switchRef.checkout",
                "command": "git",
                "cwd": cwd_json,
                "argumentCount": 3,
                "exitCode": 1,
                "stdoutLength": 0,
                "detail": "Your local changes would be overwritten by switching branches. Commit, stash, or discard them, then switch again."
            }),
        );
        assert_eq!(
            git_output(repo, &["rev-parse", "--abbrev-ref", "topic@{upstream}"]).trim(),
            "origin/topic"
        );
        assert_eq!(
            git_output(repo, &["branch", "--show-current"]).trim(),
            "main"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).expect("read a.txt"),
            "dirty\n"
        );

        run_git(repo, &["checkout", "--", "a.txt"]);
        run_git(repo, &["checkout", "-q", "--detach", "HEAD"]);
        assert_eq!(
            create_and_switch_ref("git", &cwd, "made", None)
                .await
                .expect("create and switch"),
            json!({"refName": "made"})
        );
        assert_eq!(
            git_output(repo, &["branch", "--show-current"]).trim(),
            "made"
        );
    }
}
