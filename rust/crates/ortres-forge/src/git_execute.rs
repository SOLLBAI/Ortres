#![allow(dead_code)]
//! `executeGit` and `retryWhileConfigLocked` from `GitVcsDriverCore.ts`.

use serde_json::Value;
use std::time::Duration;

use crate::git::{Collect, Watch, collect_watched};
use crate::git_command_error::{context_error, exit_error, output_exceeded_error, timed_out_error};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(30_000);
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 1_000_000;

/// One `executeGit` call.
pub struct GitRun<'a> {
    pub operation: &'a str,
    pub cwd: &'a str,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub stdin: Option<String>,
    /// `None` = Node's `timeoutMs: null`.
    pub timeout: Option<Duration>,
    pub max_output: usize,
    pub append_truncation_marker: bool,
    pub allow_non_zero_exit: bool,
    pub fallback_error_detail: Option<&'a str>,
}

impl<'a> GitRun<'a> {
    /// Defaults: no env, no stdin, `Some(DEFAULT_TIMEOUT)`, `DEFAULT_MAX_OUTPUT_BYTES`, false, false, `None`.
    pub fn new(operation: &'a str, cwd: &'a str, args: Vec<String>) -> Self {
        Self {
            operation,
            cwd,
            args,
            env: Vec::new(),
            stdin: None,
            timeout: Some(DEFAULT_TIMEOUT),
            max_output: DEFAULT_MAX_OUTPUT_BYTES,
            append_truncation_marker: false,
            allow_non_zero_exit: false,
            fallback_error_detail: None,
        }
    }
}

/// `ExecuteGitResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitResult {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GitFailure {
    /// Nothing ran; Node may answer instead.
    Deferred,
    /// A `GitCommandError` JSON (see `crate::git_command_error`).
    Error(Value),
}

/// Hears each line of a run as Git writes it, also past `max_output`.
pub type OnLine<'a> = &'a (dyn Fn(&str) + Send + Sync);

/// Newline-free output past this is no line anybody reads.
const MAX_PENDING_LINE: usize = 64 * 1024;

/// Hands `on_line` each line `pending` completes, split on `\r` or `\n` as Git's progress needs.
/// `end` hands out what is left too.
pub fn emit_lines(pending: &mut Vec<u8>, on_line: OnLine<'_>, end: bool) {
    let mut start = 0;
    for index in 0..pending.len() {
        if pending[index] == b'\r' || pending[index] == b'\n' {
            if index > start {
                on_line(&String::from_utf8_lossy(&pending[start..index]));
            }
            start = index + 1;
        }
    }
    pending.drain(..start);
    if end && !pending.is_empty() {
        on_line(&String::from_utf8_lossy(pending));
    }
    if end || pending.len() > MAX_PENDING_LINE {
        pending.clear();
    }
}

/// `executeGit`. `git` is the executable (`VcsState::git()`).
pub async fn execute_git(git: &str, run: &GitRun<'_>) -> Result<GitResult, GitFailure> {
    execute_git_watched(git, run, None).await
}

/// [`execute_git`] with `progress.onStdoutLine` and `progress.onStderrLine`.
pub async fn execute_git_watched(
    git: &str,
    run: &GitRun<'_>,
    on_line: Option<OnLine<'_>>,
) -> Result<GitResult, GitFailure> {
    let mut env: Vec<(&str, &str)> = Vec::new();
    env.push(("GIT_OPTIONAL_LOCKS", "0"));
    #[cfg(windows)]
    {
        env.push(("GIT_CONFIG_COUNT", "4"));
        env.push(("GIT_CONFIG_KEY_3", "core.longpaths"));
        env.push(("GIT_CONFIG_VALUE_3", "true"));
    }
    for (key, value) in &run.env {
        env.push((key.as_str(), value.as_str()));
    }
    let args: Vec<&str> = run.args.iter().map(String::as_str).collect();
    let stdin = run.stdin.as_ref().map(|text| text.as_bytes().to_vec());
    let (mut stdout_pending, mut stderr_pending) = (Vec::new(), Vec::new());
    let mut on_stdout = |chunk: &[u8]| {
        if let Some(on_line) = on_line {
            stdout_pending.extend_from_slice(chunk);
            emit_lines(&mut stdout_pending, on_line, false);
        }
    };
    let mut on_stderr = |chunk: &[u8]| {
        if let Some(on_line) = on_line {
            stderr_pending.extend_from_slice(chunk);
            emit_lines(&mut stderr_pending, on_line, false);
        }
    };
    let watch = Watch {
        on_stdout_chunk: Some(&mut on_stdout),
        on_stderr_chunk: Some(&mut on_stderr),
        ..Watch::default()
    };
    let collected = collect_watched(
        git,
        &args,
        run.cwd,
        &env,
        stdin,
        run.timeout,
        run.max_output,
        run.append_truncation_marker,
        watch,
    )
    .await;
    if let Some(on_line) = on_line {
        emit_lines(&mut stdout_pending, on_line, true);
        emit_lines(&mut stderr_pending, on_line, true);
    }

    match collected {
        Collect::SpawnFailed => Err(GitFailure::Deferred),
        Collect::TimedOut => Err(GitFailure::Error(timed_out_error(
            run.operation,
            run.cwd,
            &run.args,
        ))),
        Collect::OutputExceeded { observed } => Err(GitFailure::Error(output_exceeded_error(
            run.operation,
            run.cwd,
            &run.args,
            run.max_output,
            observed,
        ))),
        Collect::ReadFailed => Err(GitFailure::Error(context_error(
            run.operation,
            run.cwd,
            &run.args,
            "Failed to read Git process output.",
        ))),
        Collect::Done(done) => {
            let stdout = String::from_utf8_lossy(&done.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&done.stderr).into_owned();
            if !run.allow_non_zero_exit && done.code != Some(0) {
                return Err(GitFailure::Error(exit_error(
                    run.operation,
                    run.cwd,
                    &run.args,
                    done.code,
                    &stdout,
                    &stderr,
                    run.fallback_error_detail,
                )));
            }
            Ok(GitResult {
                exit_code: done.code,
                stdout,
                stderr,
                stdout_truncated: done.stdout_truncated,
                stderr_truncated: done.stderr_truncated,
            })
        }
    }
}

fn is_config_locked(failure: &GitFailure) -> bool {
    match failure {
        GitFailure::Error(error) => {
            error.get("reason").and_then(Value::as_str) == Some("config_locked")
        }
        GitFailure::Deferred => false,
    }
}

/// `retryWhileConfigLocked`: calls `attempt` again while it fails with `GitFailure::Error`
/// whose `"reason"` is `"config_locked"`, at most 10 more times, sleeping 50 ms before each retry.
pub async fn retry_while_config_locked<T, F, Fut>(mut attempt: F) -> Result<T, GitFailure>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, GitFailure>>,
{
    let mut retries = 0;
    loop {
        let result = attempt().await;
        let retry = match &result {
            Err(failure) => is_config_locked(failure),
            Ok(_) => false,
        };
        if !retry || retries >= 10 {
            return result;
        }
        retries += 1;
        tokio::time::sleep(Duration::from_millis(50)).await;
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

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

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

    fn make_repo() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path();
        run_git(path, &["init", "-q", "-b", "main"]);
        run_git(path, &["config", "user.name", "T"]);
        run_git(path, &["config", "user.email", "t@example.test"]);
        run_git(path, &["config", "commit.gpgsign", "false"]);
        std::fs::write(path.join("a.txt"), "a\n").expect("write a.txt");
        run_git(path, &["add", "."]);
        run_git(path, &["commit", "-q", "-m", "init"]);
        let cwd = path.to_string_lossy().into_owned();
        (dir, cwd)
    }

    fn expect_error(result: Result<GitResult, GitFailure>) -> Value {
        let error = result.expect_err("expected GitFailure");
        assert!(
            matches!(error, GitFailure::Error(_)),
            "expected GitFailure::Error"
        );
        match error {
            GitFailure::Error(value) => value,
            GitFailure::Deferred => Value::Null,
        }
    }

    #[tokio::test]
    async fn rev_parse_reports_stdout() {
        let (_dir, cwd) = make_repo();
        let args = strings(&["rev-parse", "--is-inside-work-tree"]);
        let result = execute_git("git", &GitRun::new("Op.x", &cwd, args))
            .await
            .expect("ok");
        assert_eq!(
            result,
            GitResult {
                exit_code: Some(0),
                stdout: "true\n".to_owned(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
            }
        );
    }

    #[tokio::test]
    async fn non_zero_exit_builds_exit_error() {
        let (_dir, cwd) = make_repo();
        let args = strings(&["show-ref", "--verify", "--quiet", "refs/heads/nope"]);
        let result = execute_git("git", &GitRun::new("Op.x", &cwd, args.clone())).await;
        let expected = exit_error("Op.x", &cwd, &args, Some(1), "", "", None);
        assert_eq!(result, Err(GitFailure::Error(expected.clone())));
        assert_eq!(
            expected["detail"],
            "Git command exited with a non-zero status."
        );
        assert!(expected.get("reason").is_none());

        let mut run = GitRun::new("Op.x", &cwd, args);
        run.allow_non_zero_exit = true;
        let result = execute_git("git", &run).await.expect("ok");
        assert_eq!(result.exit_code, Some(1));
    }

    #[tokio::test]
    async fn zero_timeout_times_out() {
        let (_dir, cwd) = make_repo();
        let args = strings(&["status"]);
        let mut run = GitRun::new("Op.x", &cwd, args.clone());
        run.timeout = Some(Duration::ZERO);
        let result = execute_git("git", &run).await;
        assert_eq!(
            result,
            Err(GitFailure::Error(timed_out_error("Op.x", &cwd, &args)))
        );
    }

    #[tokio::test]
    async fn output_cap_errors_or_truncates() {
        let (_dir, cwd) = make_repo();
        let args = strings(&["log", "-1", "--format=%H"]);
        let mut run = GitRun::new("Op.x", &cwd, args.clone());
        run.max_output = 5;
        let value = expect_error(execute_git("git", &run).await);
        assert_eq!(
            value["detail"],
            "Git output exceeded 5 bytes and was truncated."
        );
        assert_eq!(value["argumentCount"], json!(3));
        assert!(
            value["outputLength"].as_u64().expect("number") > 5,
            "outputLength should exceed 5"
        );

        let mut truncating = GitRun::new("Op.x", &cwd, args);
        truncating.max_output = 5;
        truncating.append_truncation_marker = true;
        let result = execute_git("git", &truncating).await.expect("ok");
        let hash = git_output(Path::new(&cwd), &["rev-parse", "HEAD"]);
        let expected_stdout: String = hash.chars().take(5).collect();
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.stdout, expected_stdout);
        assert!(result.stdout_truncated);
        assert!(!result.stderr_truncated);
    }

    #[tokio::test]
    async fn hears_the_lines_of_both_streams_past_the_output_cap() {
        let (_dir, cwd) = make_repo();
        let heard = std::sync::Mutex::new(Vec::new());
        let on_line = |line: &str| heard.lock().expect("lock").push(line.to_owned());
        let alias = "alias.talk=!printf 'one 1%%\\rone 2%%\\ntwo' && printf 'three\\n\\nfour' >&2";
        let mut run = GitRun::new("Op.x", &cwd, strings(&["-c", alias, "talk"]));
        run.max_output = 5;
        run.append_truncation_marker = true;
        let result = execute_git_watched("git", &run, Some(&on_line)).await;
        assert_eq!(result.expect("ok").stdout, "one 1");
        let mut heard = heard.into_inner().expect("lock");
        heard.sort();
        assert_eq!(heard, ["four", "one 1%", "one 2%", "three", "two"]);
    }

    #[tokio::test]
    async fn writes_stdin_to_hash_object() {
        let (_dir, cwd) = make_repo();
        let args = strings(&["hash-object", "--stdin"]);
        let mut run = GitRun::new("Op.x", &cwd, args);
        run.stdin = Some("a\n".to_owned());
        let result = execute_git("git", &run).await.expect("ok");
        assert_eq!(result.stdout, "78981922613b2afb6025042ff6bd878ac1994e85\n");
    }

    #[tokio::test]
    async fn server_config_survives_env_override() {
        let (_dir, cwd) = make_repo();
        let args = strings(&["config", "--get", "gc.auto"]);
        let result = execute_git("git", &GitRun::new("Op.x", &cwd, args))
            .await
            .expect("ok");
        assert_eq!(result.stdout, "0\n");

        let args = strings(&["config", "--get", "core.longpaths"]);
        let mut run = GitRun::new("Op.x", &cwd, args);
        run.allow_non_zero_exit = true;
        let result = execute_git("git", &run).await.expect("ok");
        #[cfg(windows)]
        {
            assert_eq!(result.exit_code, Some(0));
            assert_eq!(result.stdout, "true\n");
        }
        #[cfg(not(windows))]
        {
            assert_eq!(result.exit_code, Some(1));
        }
    }

    #[tokio::test]
    async fn missing_executable_hands_back() {
        let (_dir, cwd) = make_repo();
        let args = strings(&["status"]);
        let result = execute_git("git-does-not-exist-s11", &GitRun::new("Op.x", &cwd, args)).await;
        assert_eq!(result, Err(GitFailure::Deferred));
    }

    #[tokio::test]
    async fn retry_while_config_locked_cases() {
        let mut runs = 0;
        let result = retry_while_config_locked(|| {
            runs += 1;
            async { Err::<(), GitFailure>(GitFailure::Error(json!({"reason": "config_locked"}))) }
        })
        .await;
        assert_eq!(runs, 11);
        assert_eq!(
            result,
            Err(GitFailure::Error(json!({"reason": "config_locked"})))
        );

        let mut runs = 0;
        let result = retry_while_config_locked(|| {
            runs += 1;
            async { Err::<(), GitFailure>(GitFailure::Error(json!({"reason": "ref_not_found"}))) }
        })
        .await;
        assert_eq!(runs, 1);
        assert_eq!(
            result,
            Err(GitFailure::Error(json!({"reason": "ref_not_found"})))
        );

        let mut runs = 0;
        let result = retry_while_config_locked(|| {
            runs += 1;
            let current = runs;
            async move {
                if current < 3 {
                    Err::<u8, GitFailure>(GitFailure::Error(json!({"reason": "config_locked"})))
                } else {
                    Ok(42)
                }
            }
        })
        .await;
        assert_eq!(runs, 3);
        assert_eq!(result, Ok(42));

        let mut runs = 0;
        let result = retry_while_config_locked(|| {
            runs += 1;
            async { Err::<(), GitFailure>(GitFailure::Deferred) }
        })
        .await;
        assert_eq!(runs, 1);
        assert_eq!(result, Err(GitFailure::Deferred));
    }
}
