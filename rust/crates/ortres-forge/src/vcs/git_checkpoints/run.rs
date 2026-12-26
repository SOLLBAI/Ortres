//! `VcsProcess.run` for Git, as the checkpoint commands use it.

use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::{CAPTURE_OPERATION, GitCheckpoints};
use crate::git::{Collected, RunFailure, Watch, collect_command, command, ended_on_drop};
use crate::vcs_process::{
    DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_TIMEOUT, error_context, exit_error, host_environment,
    is_match, server_git_env,
};

const CAPTURE_RETRIES: usize = 2;
const CAPTURE_RETRY_DELAY: Duration = Duration::from_millis(75);

const FULL_FSYNC_ARG: &str = "core.fsyncMethod=fsync";
const BATCH_FSYNC_ARG: &str = "core.fsyncMethod=batch";
const WRITEOUT_ONLY_FSYNC_ARG: &str = "core.fsyncMethod=writeout-only";

static FSYNC_UNSUPPORTED: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)fsync error on [^\r\n]+: operation not supported(?:[\r\n]|\z)").ok()
});
static REF_NOT_WRITTEN: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)cannot update ref [^\r\n]+: couldn't write '[^\r\n]+\.lock'(?:[\r\n]|\z)").ok()
});

/// `canRetryFullFsync`. On macOS, Git's fsync uses `F_FULLFSYNC`; writeout-only still uses
/// `fsync(2)`. Network mounts can reject `F_FULLFSYNC`. Ref writes omit errno, so their bare write
/// error counts too; explicit unrelated errors remain failures. Linux writeout-only only starts
/// writeback, so it must not use this fallback.
fn can_retry_full_fsync(stderr: &str) -> bool {
    is_match(&FSYNC_UNSUPPORTED, stderr) || is_match(&REF_NOT_WRITTEN, stderr)
}

fn is_full_fsync(arg: &str) -> bool {
    arg == FULL_FSYNC_ARG || arg == BATCH_FSYNC_ARG
}

/// `VcsProcessInput`. Dropping a run ends the Git it started before the drop returns.
pub(super) struct Run<'a> {
    pub operation: &'a str,
    pub cwd: &'a str,
    /// Without the `-C <cwd>` that every run gets.
    pub args: Vec<String>,
    pub env: &'a [(String, String)],
    pub stdin: Option<Vec<u8>>,
    pub allow_non_zero_exit: bool,
    /// Of one process. Waiting for a permit does not count.
    pub timeout: Duration,
    pub max_output: usize,
    /// `outputMode: "truncate"`; `false` is `"error"`.
    pub truncate: bool,
    /// Called when a Git has started, so when it may have changed something.
    pub on_spawn: Option<&'a (dyn Fn() + Send + Sync)>,
    /// Gets all of stdout, also what `max_output` cuts off. A capture that has it is not retried.
    pub on_stdout_chunk: Option<&'a mut (dyn FnMut(&[u8]) + Send)>,
    /// When the whole run, with its wait for a permit and its retries, is over at the latest: the
    /// `Effect.timeoutOrElse` around it. The answer is then a `VcsProcessTimeoutError`.
    pub deadline: Option<Instant>,
}

/// `VcsProcessOutput`.
pub(super) struct Output {
    pub exit_code: i32,
    /// Raw bytes: a path need not be UTF-8.
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

impl Output {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

impl<'a> Run<'a> {
    pub fn new(operation: &'a str, cwd: &'a str, args: &[&str]) -> Self {
        Self {
            operation,
            cwd,
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            env: &[],
            stdin: None,
            allow_non_zero_exit: false,
            timeout: DEFAULT_TIMEOUT,
            max_output: DEFAULT_MAX_OUTPUT_BYTES,
            truncate: true,
            on_spawn: None,
            on_stdout_chunk: None,
            deadline: None,
        }
    }

    /// `baseError` as the error `tag`.
    fn error(&self, tag: &str) -> Value {
        let argument_count = self.args.len() + 2;
        error_context(tag, self.operation, "git", self.cwd, argument_count)
    }

    fn timed_out(&self) -> Value {
        let mut error = self.error("VcsProcessTimeoutError");
        error["timeoutMs"] = json!(u64::try_from(self.timeout.as_millis()).unwrap_or(u64::MAX));
        error
    }

    fn failed(&self, failure: RunFailure) -> Value {
        match failure {
            RunFailure::TimedOut => self.timed_out(),
            RunFailure::Spawn(cause) => {
                let mut error = self.error("VcsProcessSpawnError");
                error["cause"] = defect(&cause);
                error
            }
            RunFailure::OutputLimit { stream, observed } => {
                let mut error = self.error("VcsProcessOutputLimitError");
                error["stream"] = json!(stream);
                error["maxBytes"] = json!(self.max_output);
                error["observedBytes"] = json!(observed);
                error
            }
            RunFailure::Read {
                stream,
                error: cause,
            } => self.unread(stream, defect(&cause)),
        }
    }

    fn unread(&self, stream: &str, cause: Value) -> Value {
        let mut error = self.error("VcsProcessOutputReadError");
        error["stream"] = json!(stream);
        error["cause"] = cause;
        error
    }
}

/// `false`: the deadline passed before `wait` was over.
async fn is_over_before(deadline: Option<Instant>, wait: impl Future<Output = ()>) -> bool {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, wait).await.is_ok(),
        None => {
            wait.await;
            true
        }
    }
}

/// `Schema.Defect` of an `Error`.
fn defect(cause: &std::io::Error) -> Value {
    json!({ "name": "Error", "message": cause.to_string() })
}

/// `new VcsProcessExitError(…)` for an exit that the caller of a run finds wrong itself.
pub(super) fn exit_failure(
    operation: &str,
    command: &str,
    cwd: &str,
    exit_code: i32,
    detail: &str,
) -> Value {
    json!({
        "_tag": "VcsProcessExitError",
        "operation": operation,
        "command": command,
        "cwd": cwd,
        "exitCode": exit_code,
        "detail": detail,
    })
}

impl GitCheckpoints {
    /// The error is a `VcsError` as JSON.
    pub(super) async fn execute(&self, mut run: Run<'_>) -> Result<Output, Value> {
        let is_retried = run.operation == CAPTURE_OPERATION && run.on_stdout_chunk.is_none();
        let mut retries = if is_retried { CAPTURE_RETRIES } else { 0 };
        loop {
            let error = match self.execute_once(&mut run).await {
                Ok(output) => return Ok(output),
                Err(error) => error,
            };
            if is_retried {
                tracing::debug!(
                    operation = run.operation,
                    error_tag = error["_tag"].as_str(),
                    "checkpoint Git command failed"
                );
            }
            if retries == 0 || error["retryable"] != true {
                return Err(error);
            }
            retries -= 1;
            let pause = tokio::time::sleep(CAPTURE_RETRY_DELAY);
            if !is_over_before(run.deadline, pause).await {
                return Err(run.timed_out());
            }
        }
    }

    /// `runUnbounded` with one of the permits.
    async fn execute_once(&self, run: &mut Run<'_>) -> Result<Output, Value> {
        let mut permit = None;
        let acquired = is_over_before(run.deadline, async {
            // It fails only once the semaphore is closed, which this one never is.
            permit = self.processes.acquire().await.ok();
        });
        if !acquired.await {
            return Err(run.timed_out());
        }
        let args = run.args.clone();
        let mut done = self.spawn(run, &args).await?;
        if self.platform == "darwin"
            && run.operation == CAPTURE_OPERATION
            && !run.allow_non_zero_exit
            && done.code.is_some_and(|code| code != 0)
            && run.args.iter().any(|arg| is_full_fsync(arg))
            && can_retry_full_fsync(&String::from_utf8_lossy(&done.stderr))
        {
            let args: Vec<String> = (run.args.iter())
                .map(|arg| match is_full_fsync(arg) {
                    true => WRITEOUT_ONLY_FSYNC_ARG.to_owned(),
                    false => arg.clone(),
                })
                .collect();
            done = self.spawn(run, &args).await?;
        }
        drop(permit);

        let Some(exit_code) = done.code else {
            let cause = json!({
                "name": "Error",
                "message": "the process ended without an exit code",
            });
            return Err(run.unread("exitCode", cause));
        };
        let stderr = String::from_utf8_lossy(&done.stderr).into_owned();
        if exit_code != 0 && !run.allow_non_zero_exit {
            let context = run.error("VcsProcessExitError");
            let truncated = done.stderr_truncated;
            return Err(exit_error(
                context, exit_code, &stderr, truncated, None, None,
            ));
        }
        // With a failure of its own, Git has said why it did not read on.
        if let (0, Some(cause)) = (exit_code, &done.stdin_error) {
            let mut error = run.error("VcsProcessStdinWriteError");
            error["stdinBytes"] = json!(run.stdin.as_ref().map_or(0, Vec::len));
            error["cause"] = defect(cause);
            return Err(error);
        }
        Ok(Output {
            exit_code,
            stdout: done.stdout,
            stderr,
            stdout_truncated: done.stdout_truncated,
            stderr_truncated: done.stderr_truncated,
        })
    }

    /// `spawn`: Git starts in this process's own folder, so a `cwd` that is gone is Git's to report.
    async fn spawn(&self, run: &mut Run<'_>, args: &[String]) -> Result<Collected, Value> {
        let mut timeout = run.timeout;
        if let Some(deadline) = run.deadline {
            timeout = timeout.min(deadline.saturating_duration_since(Instant::now()));
            if timeout.is_zero() {
                return Err(run.timed_out());
            }
        }
        let env: Vec<(&str, &str)> = (run.env.iter())
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let env = server_git_env(&host_environment(), &env, self.platform);
        let done = ended_on_drop(async {
            let args: Vec<&str> = (["-C", run.cwd].into_iter())
                .chain(args.iter().map(String::as_str))
                .collect();
            let mut git = command(&self.git, &args, run.stdin.is_some());
            git.env_clear().envs(env);
            let watch = Watch {
                on_spawn: run.on_spawn,
                on_stdout_chunk: match &mut run.on_stdout_chunk {
                    Some(on_chunk) => Some(&mut **on_chunk),
                    None => None,
                },
            };
            let stdin = run.stdin.as_deref();
            let limit = run.max_output;
            collect_command(git, stdin, Some(timeout), limit, run.truncate, watch).await
        });
        done.await.map_err(|failure| run.failed(failure))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "run_tests.rs"]
mod tests;
