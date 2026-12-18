#![allow(dead_code)]

use std::time::Duration;

use serde_json::Value;

use crate::git_command_error::{context_error, exit_error};
use crate::git_execute::{GitFailure, GitRun, execute_git};
use crate::git_failure_detail::{fetch_failure_detail, is_ref_lock_failure};
use crate::git_pull::{
    branch_merge_key, branch_remote_key, config_get_args, current_branch_args, head_sha_args,
    head_verify_args, merge_refs_args, parse_config_value, parse_current_branch, parse_merge_refs,
    parse_sha, parse_upstream_ref, precheck, pull_args, pull_result, pull_status, retry_args,
    unborn_upstream, upstream_args,
};
use crate::list_refs::branch_name_from_head_ref;

fn handback_as_context_error(operation: &str, cwd: &str, args: &[String]) -> GitFailure {
    GitFailure::Error(context_error(
        operation,
        cwd,
        args,
        "Failed to spawn Git process.",
    ))
}

/// The background status fetch of the branch's remote, which Node's `pullCurrentBranch`
/// claims (if queued) or waits for (if running) before its own fetch
/// (`claimStatusFetch` in `GitVcsDriverCore.ts`). The status fetches run in Node.
pub trait StatusFetchClaim: Sync {
    type Guard: Send;
    /// Holds the claim until `settle`; `None` when it could not be taken, and then nothing
    /// has been written yet.
    fn claim(&self, remote: &str) -> impl Future<Output = Option<Self::Guard>> + Send;
    /// Ends the claim. The claimed fetch is skipped only when `ok && !fetched_upstream_only`,
    /// as Node settles it.
    fn settle(
        &self,
        guard: Self::Guard,
        ok: bool,
        fetched_upstream_only: bool,
    ) -> impl Future<Output = ()> + Send;
}

/// No status fetch to claim, for a caller that is alone with the repository.
pub struct NoStatusFetchClaim;

impl StatusFetchClaim for NoStatusFetchClaim {
    type Guard = ();
    async fn claim(&self, _remote: &str) -> Option<()> {
        Some(())
    }
    async fn settle(&self, (): (), _ok: bool, _fetched_upstream_only: bool) {}
}

/// `pullCurrentBranch`: `VcsPullResult` JSON or the error.
pub async fn pull_current_branch(git: &str, cwd: &str) -> Result<Value, GitFailure> {
    pull_current_branch_claimed(git, cwd, &NoStatusFetchClaim).await
}

/// `pullCurrentBranch`, which reads `branch.<b>.remote` once the prechecks pass and claims
/// that remote's status fetch before the pull. Every `GitFailure::HandBack` it returns is
/// from before the pull ran.
pub async fn pull_current_branch_claimed<C: StatusFetchClaim>(
    git: &str,
    cwd: &str,
    claim: &C,
) -> Result<Value, GitFailure> {
    // 1. Concurrently read branch and upstream
    let branch_run = GitRun {
        operation: "GitVcsDriver.pullCurrentBranch.branch",
        cwd,
        args: current_branch_args(),
        env: Vec::new(),
        stdin: None,
        timeout: Some(Duration::from_millis(5_000)),
        max_output: crate::git_execute::DEFAULT_MAX_OUTPUT_BYTES,
        append_truncation_marker: false,
        allow_non_zero_exit: true,
        fallback_error_detail: None,
    };
    let upstream_run = GitRun {
        operation: "GitVcsDriver.resolveCurrentUpstream",
        cwd,
        args: upstream_args(),
        env: Vec::new(),
        stdin: None,
        timeout: Some(crate::git_execute::DEFAULT_TIMEOUT),
        max_output: crate::git_execute::DEFAULT_MAX_OUTPUT_BYTES,
        append_truncation_marker: false,
        allow_non_zero_exit: true,
        fallback_error_detail: None,
    };

    let (branch_result, upstream_result) = tokio::join!(
        execute_git(git, &branch_run),
        execute_git(git, &upstream_run)
    );

    // HandBack before step 5 returns as is
    let branch_result = match branch_result {
        Ok(r) => r,
        Err(e) => return Err(e),
    };
    let upstream_result = match upstream_result {
        Ok(r) => r,
        Err(e) => return Err(e),
    };

    let exit_code_for_parse = branch_result.exit_code.unwrap_or(1);
    let ref_name = parse_current_branch(exit_code_for_parse, &branch_result.stdout);
    let mut upstream_ref = parse_upstream_ref(&upstream_result.stdout);

    // 2. If upstream None and ref_name Some non-empty: check head verify
    if upstream_ref.is_none()
        && let Some(ref rn) = ref_name
        && !rn.is_empty()
    {
        let head_verify_run = GitRun {
            operation: "GitVcsDriver.pullCurrentBranch.head",
            cwd,
            args: head_verify_args(),
            env: Vec::new(),
            stdin: None,
            timeout: Some(crate::git_execute::DEFAULT_TIMEOUT),
            max_output: crate::git_execute::DEFAULT_MAX_OUTPUT_BYTES,
            append_truncation_marker: false,
            allow_non_zero_exit: true,
            fallback_error_detail: None,
        };
        let head_verify_res = match execute_git(git, &head_verify_run).await {
            Ok(r) => r,
            Err(e) => return Err(e),
        };
        if head_verify_res.exit_code != Some(0) {
            // read remote and merge config
            let remote_key = branch_remote_key(rn);
            let merge_key = branch_merge_key(rn);
            let remote_run = GitRun {
                operation: "GitVcsDriver.readConfigValue",
                cwd,
                args: config_get_args(&remote_key),
                env: Vec::new(),
                stdin: None,
                timeout: Some(crate::git_execute::DEFAULT_TIMEOUT),
                max_output: crate::git_execute::DEFAULT_MAX_OUTPUT_BYTES,
                append_truncation_marker: false,
                allow_non_zero_exit: true,
                fallback_error_detail: None,
            };
            let merge_run = GitRun {
                operation: "GitVcsDriver.readConfigValue",
                cwd,
                args: config_get_args(&merge_key),
                env: Vec::new(),
                stdin: None,
                timeout: Some(crate::git_execute::DEFAULT_TIMEOUT),
                max_output: crate::git_execute::DEFAULT_MAX_OUTPUT_BYTES,
                append_truncation_marker: false,
                allow_non_zero_exit: true,
                fallback_error_detail: None,
            };
            let (remote_res, merge_res) =
                tokio::join!(execute_git(git, &remote_run), execute_git(git, &merge_run));
            let remote_res = match remote_res {
                Ok(r) => r,
                Err(e) => return Err(e),
            };
            let merge_res = match merge_res {
                Ok(r) => r,
                Err(e) => return Err(e),
            };
            let remote_val = parse_config_value(&remote_res.stdout);
            let merge_val = parse_config_value(&merge_res.stdout);
            upstream_ref = unborn_upstream(remote_val.as_deref(), merge_val.as_deref());
        }
    }

    // 3. precheck
    if let Err(detail) = precheck(ref_name.as_deref(), upstream_ref.as_deref()) {
        return Err(GitFailure::Error(context_error(
            "GitVcsDriver.pullCurrentBranch",
            cwd,
            &pull_args(),
            detail,
        )));
    }

    // ref_name guaranteed Some after precheck; if not, treat as detached
    let ref_name_str = match ref_name {
        Some(name) => name,
        None => {
            return Err(GitFailure::Error(context_error(
                "GitVcsDriver.pullCurrentBranch",
                cwd,
                &pull_args(),
                "Cannot pull from detached HEAD.",
            )));
        }
    };

    // 4. The remote whose status fetch the pull claims: `readConfigValue(branch.<b>.remote)`.
    let remote_run = GitRun {
        operation: "GitVcsDriver.readConfigValue",
        cwd,
        args: config_get_args(&branch_remote_key(&ref_name_str)),
        env: Vec::new(),
        stdin: None,
        timeout: Some(crate::git_execute::DEFAULT_TIMEOUT),
        max_output: crate::git_execute::DEFAULT_MAX_OUTPUT_BYTES,
        append_truncation_marker: false,
        allow_non_zero_exit: true,
        fallback_error_detail: None,
    };
    let remote = parse_config_value(&execute_git(git, &remote_run).await?.stdout);
    let guard = match remote {
        Some(remote) => Some(claim.claim(&remote).await.ok_or(GitFailure::HandBack)?),
        None => None,
    };
    let mut fetched_upstream_only = false;
    let result = pull_claimed(
        git,
        cwd,
        &ref_name_str,
        upstream_ref.as_deref(),
        &mut fetched_upstream_only,
    )
    .await;
    if let Some(guard) = guard {
        claim
            .settle(guard, result.is_ok(), fetched_upstream_only)
            .await;
    }
    result
}

/// The pull itself, once its remote's status fetch is claimed. `fetched_upstream_only` is
/// set when the ref-lock retry fetched only the configured upstream, leaving the other
/// remote-tracking refs stale.
async fn pull_claimed(
    git: &str,
    cwd: &str,
    ref_name_str: &str,
    upstream_ref: Option<&str>,
    fetched_upstream_only: &mut bool,
) -> Result<Value, GitFailure> {
    // 5. beforeSha
    let before_run = GitRun {
        operation: "GitVcsDriver.pullCurrentBranch.beforeSha",
        cwd,
        args: head_sha_args(),
        env: Vec::new(),
        stdin: None,
        timeout: Some(crate::git_execute::DEFAULT_TIMEOUT),
        max_output: crate::git_execute::DEFAULT_MAX_OUTPUT_BYTES,
        append_truncation_marker: false,
        allow_non_zero_exit: true,
        fallback_error_detail: None,
    };
    let before_res = match execute_git(git, &before_run).await {
        Ok(r) => r,
        Err(e) => return Err(e),
    };
    let before_sha = parse_sha(&before_res.stdout);

    // 6. pull
    let mut pull_args_vec = pull_args();
    let pull_run = GitRun {
        operation: "GitVcsDriver.pullCurrentBranch.pull",
        cwd,
        args: pull_args_vec.clone(),
        env: Vec::new(),
        stdin: None,
        timeout: None,
        max_output: crate::git_execute::DEFAULT_MAX_OUTPUT_BYTES,
        append_truncation_marker: true,
        allow_non_zero_exit: true,
        fallback_error_detail: None,
    };
    let mut result = match execute_git(git, &pull_run).await {
        Ok(r) => r,
        Err(GitFailure::HandBack) => {
            return Err(handback_as_context_error(
                "GitVcsDriver.pullCurrentBranch.pull",
                cwd,
                &pull_args_vec,
            ));
        }
        Err(e) => return Err(e),
    };

    // 7. retry on ref lock failure
    if result.exit_code != Some(0) && is_ref_lock_failure(&result.stderr) {
        // concurrently read remote, merge_refs, current_branch, current_sha
        let remote_key = branch_remote_key(ref_name_str);
        let remote_run2 = GitRun {
            operation: "GitVcsDriver.readConfigValue",
            cwd,
            args: config_get_args(&remote_key),
            env: Vec::new(),
            stdin: None,
            timeout: Some(crate::git_execute::DEFAULT_TIMEOUT),
            max_output: crate::git_execute::DEFAULT_MAX_OUTPUT_BYTES,
            append_truncation_marker: false,
            allow_non_zero_exit: true,
            fallback_error_detail: None,
        };
        let merge_refs_run = GitRun {
            operation: "GitVcsDriver.pullCurrentBranch.mergeRefs",
            cwd,
            args: merge_refs_args(ref_name_str),
            env: Vec::new(),
            stdin: None,
            timeout: Some(crate::git_execute::DEFAULT_TIMEOUT),
            max_output: crate::git_execute::DEFAULT_MAX_OUTPUT_BYTES,
            append_truncation_marker: false,
            allow_non_zero_exit: true,
            fallback_error_detail: None,
        };
        let current_branch_run = GitRun {
            operation: "GitVcsDriver.pullCurrentBranch.currentBranch",
            cwd,
            args: current_branch_args(),
            env: Vec::new(),
            stdin: None,
            timeout: Some(crate::git_execute::DEFAULT_TIMEOUT),
            max_output: crate::git_execute::DEFAULT_MAX_OUTPUT_BYTES,
            append_truncation_marker: false,
            allow_non_zero_exit: true,
            fallback_error_detail: None,
        };
        let current_sha_run = GitRun {
            operation: "GitVcsDriver.pullCurrentBranch.currentSha",
            cwd,
            args: head_sha_args(),
            env: Vec::new(),
            stdin: None,
            timeout: Some(crate::git_execute::DEFAULT_TIMEOUT),
            max_output: crate::git_execute::DEFAULT_MAX_OUTPUT_BYTES,
            append_truncation_marker: false,
            allow_non_zero_exit: false,
            fallback_error_detail: None,
        };

        // Need to run concurrently: remote, merge_refs, current_branch, current_sha
        let (remote_r, merge_refs_r, current_branch_r, current_sha_r) = tokio::join!(
            execute_git(git, &remote_run2),
            execute_git(git, &merge_refs_run),
            execute_git(git, &current_branch_run),
            execute_git(git, &current_sha_run)
        );

        let remote_r = match remote_r {
            Ok(r) => r,
            Err(GitFailure::HandBack) => {
                return Err(handback_as_context_error(
                    "GitVcsDriver.readConfigValue",
                    cwd,
                    &config_get_args(&branch_remote_key(ref_name_str)),
                ));
            }
            Err(e) => return Err(e),
        };
        let merge_refs_r = match merge_refs_r {
            Ok(r) => r,
            Err(GitFailure::HandBack) => {
                return Err(handback_as_context_error(
                    "GitVcsDriver.pullCurrentBranch.mergeRefs",
                    cwd,
                    &merge_refs_args(ref_name_str),
                ));
            }
            Err(e) => return Err(e),
        };
        let current_branch_r = match current_branch_r {
            Ok(r) => r,
            Err(GitFailure::HandBack) => {
                return Err(handback_as_context_error(
                    "GitVcsDriver.pullCurrentBranch.currentBranch",
                    cwd,
                    &current_branch_args(),
                ));
            }
            Err(e) => return Err(e),
        };
        let current_sha_r = match current_sha_r {
            Ok(r) => r,
            Err(GitFailure::HandBack) => {
                return Err(handback_as_context_error(
                    "GitVcsDriver.pullCurrentBranch.currentSha",
                    cwd,
                    &head_sha_args(),
                ));
            }
            Err(e) => return Err(e),
        };

        let remote_val = parse_config_value(&remote_r.stdout);
        let merge_refs_vec = parse_merge_refs(&merge_refs_r.stdout);
        // branch_name_from_head_ref whatever the exit code
        let current_branch_val = branch_name_from_head_ref(&current_branch_r.stdout);
        let current_sha_val = parse_sha(&current_sha_r.stdout);

        if let Some(retry_vec) = retry_args(
            true,
            ref_name_str,
            remote_val.as_deref(),
            &merge_refs_vec,
            current_branch_val.as_deref(),
            &current_sha_val,
            &before_sha,
        ) {
            pull_args_vec = retry_vec.clone();
            *fetched_upstream_only = true;
            let retry_run = GitRun {
                operation: "GitVcsDriver.pullCurrentBranch.pull",
                cwd,
                args: retry_vec,
                env: Vec::new(),
                stdin: None,
                timeout: None,
                max_output: crate::git_execute::DEFAULT_MAX_OUTPUT_BYTES,
                append_truncation_marker: true,
                allow_non_zero_exit: true,
                fallback_error_detail: None,
            };
            result = match execute_git(git, &retry_run).await {
                Ok(r) => r,
                Err(GitFailure::HandBack) => {
                    return Err(handback_as_context_error(
                        "GitVcsDriver.pullCurrentBranch.pull",
                        cwd,
                        &pull_args_vec,
                    ));
                }
                Err(e) => return Err(e),
            };
        }
    }

    // 8. If still non-zero
    if result.exit_code != Some(0) {
        let detail = fetch_failure_detail(&result.stderr).unwrap_or("git pull failed");
        return Err(GitFailure::Error(exit_error(
            "GitVcsDriver.pullCurrentBranch.pull",
            cwd,
            &pull_args_vec,
            result.exit_code,
            &result.stdout,
            &result.stderr,
            Some(detail),
        )));
    }

    // 9. afterSha
    let after_run = GitRun {
        operation: "GitVcsDriver.pullCurrentBranch.afterSha",
        cwd,
        args: head_sha_args(),
        env: Vec::new(),
        stdin: None,
        timeout: Some(crate::git_execute::DEFAULT_TIMEOUT),
        max_output: crate::git_execute::DEFAULT_MAX_OUTPUT_BYTES,
        append_truncation_marker: false,
        allow_non_zero_exit: true,
        fallback_error_detail: None,
    };
    let after_res = match execute_git(git, &after_run).await {
        Ok(r) => r,
        Err(GitFailure::HandBack) => {
            return Err(handback_as_context_error(
                "GitVcsDriver.pullCurrentBranch.afterSha",
                cwd,
                &head_sha_args(),
            ));
        }
        Err(e) => return Err(e),
    };
    let after_sha = parse_sha(&after_res.stdout);

    Ok(pull_result(
        pull_status(&before_sha, &after_sha),
        ref_name_str,
        upstream_ref,
    ))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use serde_json::{Value, json};

    use crate::git_execute::GitFailure;

    use super::pull_current_branch;

    fn run_git(cwd: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(cwd)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    }

    fn git_rev_parse_head(cwd: &Path) -> String {
        let output = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(cwd)
            .output()
            .expect("git rev-parse");
        assert!(output.status.success());
        String::from_utf8(output.stdout)
            .expect("utf8")
            .trim()
            .to_owned()
    }

    fn error_without_stderr_length(value: Value) -> Value {
        let mut obj = value.as_object().expect("object").clone();
        obj.remove("stderrLength");
        Value::Object(obj)
    }

    fn assert_positive_stderr_length(value: &Value) {
        let len = value
            .get("stderrLength")
            .and_then(|n| n.as_u64())
            .expect("stderrLength must be a number >0");
        assert!(len > 0, "stderrLength must be >0, got {len}");
    }

    #[tokio::test]
    async fn pull_cases() {
        // Setup: repository up, clone r
        let up_dir = tempfile::tempdir().expect("tempdir up");
        let up_path = up_dir.path();
        run_git(up_path, &["init", "-q", "-b", "main"]);
        run_git(up_path, &["config", "user.name", "T"]);
        run_git(up_path, &["config", "user.email", "t@example.test"]);
        run_git(up_path, &["config", "commit.gpgsign", "false"]);
        std::fs::write(up_path.join("a.txt"), "a\n").expect("write a");
        run_git(up_path, &["add", "."]);
        run_git(up_path, &["commit", "-q", "-m", "init"]);

        let r_dir = tempfile::tempdir().expect("tempdir r");
        let r_path = r_dir.path();
        // git clone -q <up> <r>
        let status = Command::new("git")
            .args([
                "clone",
                "-q",
                up_path.to_string_lossy().as_ref(),
                r_path.to_string_lossy().as_ref(),
            ])
            .status()
            .expect("clone");
        assert!(status.success());
        run_git(r_path, &["config", "user.name", "T"]);
        run_git(r_path, &["config", "user.email", "t@example.test"]);
        run_git(r_path, &["config", "commit.gpgsign", "false"]);

        let cwd = r_path.to_string_lossy().into_owned();

        // 1. up-to-date
        let v = pull_current_branch("git", &cwd).await.expect("pull 1");
        assert_eq!(
            v,
            json!({"status":"skipped_up_to_date","refName":"main","upstreamRef":"origin/main"})
        );

        // 2. Commit b.txt in up
        std::fs::write(up_path.join("b.txt"), "b\n").expect("write b");
        run_git(up_path, &["add", "."]);
        run_git(up_path, &["commit", "-q", "-m", "b"]);
        let v = pull_current_branch("git", &cwd).await.expect("pull 2");
        assert_eq!(
            v,
            json!({"status":"pulled","refName":"main","upstreamRef":"origin/main"})
        );
        assert_eq!(git_rev_parse_head(r_path), git_rev_parse_head(up_path));

        // 3. git checkout -b local -> no upstream (exact compare, no stderrLength)
        run_git(r_path, &["checkout", "-q", "-b", "local"]);
        let err = pull_current_branch("git", &cwd)
            .await
            .expect_err("should err no upstream");
        let err_val = match err {
            GitFailure::Error(v) => v,
            GitFailure::HandBack => panic!("handback"),
        };
        // Exact match required – unexpected stderrLength fails
        let expected_no_upstream = json!({
            "_tag":"GitCommandError",
            "operation":"GitVcsDriver.pullCurrentBranch",
            "command":"git",
            "cwd": cwd,
            "argumentCount":2,
            "detail":"Current branch has no upstream configured. Push with upstream first."
        });
        assert_eq!(err_val, expected_no_upstream);

        // 4. detached HEAD (exact)
        run_git(r_path, &["checkout", "-q", "--detach", "main"]);
        let err = pull_current_branch("git", &cwd)
            .await
            .expect_err("detached");
        let err_val = match err {
            GitFailure::Error(v) => v,
            _ => panic!("handback"),
        };
        let expected_detached = json!({
            "_tag":"GitCommandError",
            "operation":"GitVcsDriver.pullCurrentBranch",
            "command":"git",
            "cwd": cwd,
            "argumentCount":2,
            "detail":"Cannot pull from detached HEAD."
        });
        assert_eq!(err_val, expected_detached);

        // 5. diverged: commit c in r and d in up
        run_git(r_path, &["checkout", "-q", "main"]);
        std::fs::write(r_path.join("c.txt"), "c\n").expect("write c");
        run_git(r_path, &["add", "."]);
        run_git(r_path, &["commit", "-q", "-m", "c"]);

        std::fs::write(up_path.join("d.txt"), "d\n").expect("write d");
        run_git(up_path, &["add", "."]);
        run_git(up_path, &["commit", "-q", "-m", "d"]);

        let err = pull_current_branch("git", &cwd)
            .await
            .expect_err("diverged");
        let err_val = match err {
            GitFailure::Error(v) => v,
            _ => panic!("handback"),
        };
        assert_positive_stderr_length(&err_val);
        let err_cmp = error_without_stderr_length(err_val);
        let expected_diverged = json!({
            "_tag":"GitCommandError",
            "operation":"GitVcsDriver.pullCurrentBranch.pull",
            "command":"git",
            "cwd": cwd,
            "argumentCount":2,
            "exitCode":128,
            "stdoutLength":0,
            "detail":"git pull failed"
        });
        assert_eq!(err_cmp, expected_diverged);

        // 6. remote unreachable
        let missing = tempfile::tempdir().expect("missing remote dir");
        let missing_path = missing.path().join("missing-remote");
        std::fs::create_dir_all(&missing_path).expect("create missing");
        let missing_str = missing_path.to_string_lossy().into_owned();
        run_git(r_path, &["remote", "set-url", "origin", &missing_str]);
        let err = pull_current_branch("git", &cwd)
            .await
            .expect_err("unreachable");
        let err_val = match err {
            GitFailure::Error(v) => v,
            _ => panic!("handback"),
        };
        assert_positive_stderr_length(&err_val);
        let err_cmp = error_without_stderr_length(err_val);
        let expected_unreachable = json!({
            "_tag":"GitCommandError",
            "operation":"GitVcsDriver.pullCurrentBranch.pull",
            "command":"git",
            "cwd": cwd,
            "argumentCount":2,
            "exitCode":1,
            "stdoutLength":0,
            "reason":"remote_unreachable",
            "detail":"Git could not access the remote repository. Check the remote URL and repository permissions on the server."
        });
        assert_eq!(err_cmp, expected_unreachable);
    }
}
