//! `VcsProcess.run` for Git, as the checkpoint commands use it.

use std::time::Duration;

use serde_json::{Value, json};

use super::GitCheckpoints;
use crate::git::{Collect, Collected, collect, ended_on_drop};

const DEFAULT_TIMEOUT: Duration = Duration::from_millis(30_000);
const DEFAULT_MAX_OUTPUT_BYTES: usize = 1_000_000;

/// `VcsProcessInput`. Dropping a run ends the Git it started before the drop returns.
pub(super) struct Run<'a> {
    pub operation: &'a str,
    pub cwd: &'a str,
    pub args: Vec<String>,
    pub env: &'a [(String, String)],
    pub stdin: Option<Vec<u8>>,
    pub allow_non_zero_exit: bool,
    pub max_output: usize,
    /// `outputMode: "truncate"`; `false` is `"error"`.
    pub truncate: bool,
}

pub(super) struct Output {
    pub exit_code: i32,
    /// Raw bytes: a path need not be UTF-8.
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub stdout_truncated: bool,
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
            max_output: DEFAULT_MAX_OUTPUT_BYTES,
            truncate: true,
        }
    }
}

fn error(run: &Run<'_>, tag: &str) -> Value {
    json!({
        "_tag": tag,
        "operation": run.operation,
        "command": "git",
        "cwd": run.cwd,
        "argumentCount": run.args.len(),
    })
}

impl GitCheckpoints {
    /// The error is a `VcsError` as JSON.
    pub(super) async fn execute(&self, run: Run<'_>) -> Result<Output, Value> {
        let args: Vec<&str> = run.args.iter().map(String::as_str).collect();
        let env: Vec<(&str, &str)> = (run.env.iter())
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let collected = ended_on_drop(collect(
            &self.git,
            &args,
            run.cwd,
            &env,
            run.stdin.clone(),
            Some(DEFAULT_TIMEOUT),
            run.max_output,
            run.truncate,
        ))
        .await;
        let Collected {
            code,
            stdout,
            stderr,
            stdout_truncated,
            ..
        } = match collected {
            Collect::Done(collected) => collected,
            Collect::SpawnFailed => return Err(error(&run, "VcsProcessSpawnError")),
            Collect::TimedOut => return Err(error(&run, "VcsProcessTimeoutError")),
            Collect::OutputExceeded { .. } => {
                return Err(error(&run, "VcsProcessOutputLimitError"));
            }
            Collect::ReadFailed => return Err(error(&run, "VcsProcessOutputReadError")),
        };
        let Some(exit_code) = code else {
            return Err(error(&run, "VcsProcessMissingExitCodeError"));
        };
        if exit_code != 0 && !run.allow_non_zero_exit {
            let mut exit = error(&run, "VcsProcessExitError");
            exit["exitCode"] = json!(exit_code);
            exit["detail"] = json!("Process exited with a non-zero status.");
            return Err(exit);
        }
        Ok(Output {
            exit_code,
            stdout,
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            stdout_truncated,
        })
    }
}
