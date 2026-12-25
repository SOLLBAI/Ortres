#![allow(dead_code)]

//! `VcsProcess.run` from `apps/server/src/vcs/VcsProcess.ts` over the ported `ProcessRunner`,
//! with the live child process spawner it needs. The checkpoint retries are not here: no source
//! control command captures a checkpoint.

use std::collections::HashMap;
use std::ffi::OsString;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::{BoxFuture, Shared};
use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use ortres_shared::host_process::repaired_environment;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::{Semaphore, oneshot};

use crate::process_runner::{
    self, ChildProcessHandle, ChildProcessSpawner, ProcessRunError, ProcessRunInput,
};
use crate::project::repository_identity::git_config_env;
use crate::server_source_control_host::{SourceControlProcessInput, SourceControlProcessOutput};

const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const DEFAULT_MAX_OUTPUT_BYTES: usize = 1_000_000;
const OUTPUT_TRUNCATED_MARKER: &str = "\n\n[truncated]";
const VCS_PROCESS_CONCURRENCY: usize = 8;
// Forge CLIs can take seconds per call; cap them together so git keeps slots.
const NON_GIT_PROCESS_CONCURRENCY: usize = VCS_PROCESS_CONCURRENCY / 2;
const GIT_INDEX_LOCKED_DETAIL: &str =
    "Git's index is locked. Wait for other Git operations to finish, then try again.";
const REPOSITORY_SELECTORS: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];
// A failing `gc --auto` reruns after every fetch and strands a full-size `tmp_pack_*` each
// time, so frequent background Git calls could fill the disk.
const SERVER_GIT_CONFIG: [(&str, &str); 3] = [
    ("safe.bareRepository", "explicit"),
    ("maintenance.auto", "false"),
    ("gc.auto", "0"),
];

pub struct VcsProcess {
    platform: String,
    environment: HashMap<String, String>,
    pub(super) processes: Semaphore,
    pub(super) non_git: Semaphore,
    pub(super) keyed: Mutex<HashMap<String, Arc<Semaphore>>>,
}

/// What the child's environment changes from the server's.
pub(super) struct Environment {
    pub(super) set: HashMap<String, String>,
    pub(super) unset: Vec<String>,
}

pub(super) fn environment_of(
    inherited: &HashMap<String, String>,
    platform: &str,
    command: &str,
    env: Option<&HashMap<String, Option<String>>>,
) -> Environment {
    let mut set = HashMap::new();
    let mut unset = Vec::new();
    if command == "git" {
        unset.extend(
            inherited
                .keys()
                .filter(|name| {
                    let name = if platform == "win32" {
                        name.to_uppercase()
                    } else {
                        (*name).clone()
                    };
                    REPOSITORY_SELECTORS.contains(&name.as_str())
                })
                .cloned(),
        );
        // Failures are read by English patterns; without LANG, macOS Git follows the system
        // language. LANGUAGE leaves LC_CTYPE, which hooks inherit, alone.
        set.insert("LANGUAGE".to_string(), "C".to_string());
    }
    let mut merged = inherited.clone();
    for (name, value) in env.into_iter().flatten() {
        match value {
            Some(value) => {
                set.insert(name.clone(), value.clone());
                merged.insert(name.clone(), value.clone());
            }
            None => {
                set.remove(name);
                merged.remove(name);
                unset.push(name.clone());
            }
        }
    }
    let mut merged: Vec<(OsString, OsString)> = merged
        .into_iter()
        .map(|(name, value)| (name.into(), value.into()))
        .collect();
    for (key, value) in SERVER_GIT_CONFIG {
        for (name, value) in git_config_env(&merged, key, value, platform) {
            merged.retain(|(other, _)| *other != name);
            merged.push((name.clone(), value.clone()));
            set.insert(
                name.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            );
        }
    }
    Environment { set, unset }
}

fn exit_failure_kind(stderr: &str, command_kind: Option<String>) -> String {
    let normalized = stderr.to_lowercase();
    let has = |texts: &[&str]| texts.iter().any(|text| normalized.contains(text));
    let kind = command_kind.as_deref();
    if kind == Some("authentication")
        || has(&[
            "authentication failed",
            "not logged in",
            "no oauth token",
            "unauthorized",
        ])
    {
        return "authentication".to_string();
    }
    if kind == Some("rate-limited")
        || has(&[
            "api rate limit",
            "rate limit exceeded",
            "secondary rate limit",
            "too many requests",
            "http 429",
        ])
    {
        return "rate-limited".to_string();
    }
    command_kind.unwrap_or_else(|| "command-failed".to_string())
}

fn is_transient_git_exit(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        let line = line.to_lowercase();
        let lock_exists = line.contains("unable to create ")
            && (line.contains(".lock': file exists")
                || line.contains(".lock\": file exists")
                || line.contains(".lock: file exists"));
        let vanished = ["unable to stat", "lstat(", "error: open("]
            .iter()
            .any(|start| line.contains(start))
            && line.contains(": no such file or directory");
        lock_exists || vanished
    })
}

fn is_index_locked(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        let line = line.to_lowercase();
        let line = line.trim_end_matches('.');
        line.starts_with("fatal: unable to create ")
            && ["/index.lock': file exists", "\\index.lock': file exists"]
                .iter()
                .any(|end| line.ends_with(end))
    })
}

fn context(input: &SourceControlProcessInput, tag: &str) -> Value {
    json!({
        "_tag": tag,
        "operation": input.operation,
        "command": input.command,
        "cwd": input.cwd,
        "argumentCount": input.args.len(),
    })
}

fn process_error(input: &SourceControlProcessInput, error: ProcessRunError) -> Value {
    match error {
        ProcessRunError::ProcessSpawnError(error) => {
            let mut wire = context(input, "VcsProcessSpawnError");
            wire["cause"] = error.cause;
            wire
        }
        ProcessRunError::ProcessOutputLimitError(error) => {
            let mut wire = context(input, "VcsProcessOutputLimitError");
            wire["stream"] = json!(error.stream);
            wire["maxBytes"] = json!(error.max_bytes);
            wire["observedBytes"] = json!(error.observed_bytes);
            wire
        }
        ProcessRunError::ProcessTimeoutError(error) => {
            let mut wire = context(input, "VcsProcessTimeoutError");
            wire["timeoutMs"] = json!(error.timeout_ms);
            wire
        }
        ProcessRunError::ProcessStdinError(error) => {
            let mut wire = context(input, "VcsProcessStdinWriteError");
            wire["stdinBytes"] = json!(error.stdin_bytes);
            wire["cause"] = error.cause;
            wire
        }
        ProcessRunError::ProcessReadError(error) => {
            let mut wire = context(input, "VcsProcessOutputReadError");
            wire["stream"] = json!(error.stream);
            wire["cause"] = error.cause;
            wire
        }
    }
}

pub(super) fn exit_error(
    input: &SourceControlProcessInput,
    code: i32,
    stderr: &str,
    truncated: bool,
) -> Value {
    let classified = input
        .classify_failure
        .as_ref()
        .and_then(|classify| classify(stderr));
    let kind = exit_failure_kind(stderr, classified);
    let mut detail = match kind.as_str() {
        "authentication" => "Authentication failed.",
        "rate-limited" => "API rate limit exceeded.",
        "not-found" => input
            .not_found_detail
            .as_deref()
            .unwrap_or("VCS resource not found."),
        _ => "Process exited with a non-zero status.",
    };
    let git = input.command == "git";
    if git && is_index_locked(stderr) {
        detail = GIT_INDEX_LOCKED_DETAIL;
    }
    let mut wire = context(input, "VcsProcessExitError");
    wire["exitCode"] = json!(code);
    wire["detail"] = json!(detail);
    wire["failureKind"] = json!(kind);
    if git && kind == "command-failed" && is_transient_git_exit(stderr) {
        wire["retryable"] = json!(true);
    }
    wire["stderrLength"] = json!(stderr.encode_utf16().count());
    wire["stderrTruncated"] = json!(truncated);
    wire
}

impl VcsProcess {
    pub fn new(platform: &str, environment: HashMap<String, String>) -> Self {
        Self {
            platform: platform.to_string(),
            environment,
            processes: Semaphore::new(VCS_PROCESS_CONCURRENCY),
            non_git: Semaphore::new(NON_GIT_PROCESS_CONCURRENCY),
            keyed: Mutex::new(HashMap::new()),
        }
    }

    async fn run_unbounded(
        &self,
        input: &SourceControlProcessInput,
    ) -> Result<SourceControlProcessOutput, Value> {
        // Node sends the environment it repaired after ortresd has started.
        let inherited = repaired_environment().merged(self.environment.clone());
        let environment = environment_of(
            &inherited,
            &self.platform,
            &input.command,
            input.env.as_ref(),
        );
        let runner = process_runner::make(
            Arc::new(Spawner {
                inherited: inherited.clone(),
                unset: environment.unset,
                has_stdin: input.stdin.is_some(),
            }),
            &self.platform,
            inherited,
            None,
        );
        let marker = if input.append_truncation_marker == Some(true) {
            OUTPUT_TRUNCATED_MARKER
        } else {
            ""
        };
        let output = runner
            .run(ProcessRunInput {
                command: input.command.clone(),
                args: input.args.clone(),
                cwd: Some(input.cwd.clone()),
                spawn_cwd: input.spawn_cwd.clone(),
                timeout: Some(input.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS).to_string()),
                env: Some(environment.set),
                stdin: input.stdin.clone(),
                on_stdout_chunk: input.on_stdout_chunk.clone(),
                on_spawn: None,
                max_output_bytes: Some(input.max_output_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES)),
                output_mode: Some(
                    input
                        .output_mode
                        .clone()
                        .unwrap_or_else(|| "truncate".to_string()),
                ),
                truncated_marker: Some(marker.to_string()),
                timeout_behavior: Some("error".to_string()),
            })
            .await
            .map_err(|error| process_error(input, error))?;
        let Some(code) = output.code else {
            return Err(context(input, "VcsProcessMissingExitCodeError"));
        };
        if input.allow_non_zero_exit != Some(true) && code != 0 {
            return Err(exit_error(
                input,
                code,
                &output.stderr,
                output.stderr_truncated,
            ));
        }
        Ok(SourceControlProcessOutput {
            exit_code: json!(code),
            stdout: output.stdout,
            stderr: output.stderr,
            stdout_truncated: output.stdout_truncated,
            stderr_truncated: output.stderr_truncated,
            stdout_invalid_utf8: Some(output.stdout_invalid_utf8),
            stderr_invalid_utf8: Some(output.stderr_invalid_utf8),
        })
    }

    pub async fn run(
        &self,
        input: SourceControlProcessInput,
    ) -> Result<SourceControlProcessOutput, Value> {
        let keyed = input.concurrency.as_ref().map(|(key, limit)| {
            Arc::clone(
                self.keyed
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .entry(key.clone())
                    .or_insert_with(|| Arc::new(Semaphore::new(*limit))),
            )
        });
        // A permit fails only once its semaphore is closed, which none of these is.
        let _keyed = match &keyed {
            Some(semaphore) => semaphore.acquire().await.ok(),
            None => None,
        };
        let _non_git = if input.command == "git" {
            None
        } else {
            self.non_git.acquire().await.ok()
        };
        let _process = self.processes.acquire().await.ok();
        self.run_unbounded(&input).await
    }
}

struct Spawner {
    /// The server's environment, which a child gets as it would from Node's `process.env`.
    inherited: HashMap<String, String>,
    unset: Vec<String>,
    has_stdin: bool,
}

type Exit = Shared<BoxFuture<'static, Result<i32, String>>>;

struct Child {
    stdin: Mutex<Option<ChildStdin>>,
    stdout: Mutex<Option<ChildStdout>>,
    stderr: Mutex<Option<ChildStderr>>,
    exit: Exit,
    /// Dropped with the handle, which kills a process still running.
    _kill: oneshot::Sender<()>,
}

fn take<T>(slot: &Mutex<Option<T>>) -> Option<T> {
    slot.lock().unwrap_or_else(PoisonError::into_inner).take()
}

fn chunks(
    source: Option<impl AsyncRead + Unpin + Send + 'static>,
) -> BoxStream<'static, Result<Vec<u8>, Value>> {
    stream::unfold(source, |source| async move {
        let mut source = source?;
        let mut chunk = vec![0; 8192];
        match source.read(&mut chunk).await {
            Ok(0) => None,
            Ok(read) => {
                chunk.truncate(read);
                Some((Ok(chunk), Some(source)))
            }
            Err(error) => Some((Err(json!(error.to_string())), None)),
        }
    })
    .boxed()
}

impl ChildProcessHandle for Child {
    fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        chunks(take(&self.stdout))
    }

    fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        chunks(take(&self.stderr))
    }

    fn write_stdin(&self, input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
        let stdin = take(&self.stdin);
        Box::pin(async move {
            let Some(mut stdin) = stdin else {
                return Ok(());
            };
            stdin
                .write_all(&input)
                .await
                .map_err(|error| json!(error.to_string()))
        })
    }

    fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
        let exit = self.exit.clone();
        Box::pin(async move { exit.await.map_err(Value::String) })
    }
}

#[cfg(windows)]
fn shell_command(line: &str) -> Command {
    let mut command = Command::new(std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into()));
    // cmd reads the rest of the line itself, so it is passed as written.
    command
        .args(["/d", "/s", "/c"])
        .raw_arg(format!("\"{line}\""));
    command
}

#[cfg(not(windows))]
fn shell_command(line: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", line]);
    command
}

impl ChildProcessSpawner for Spawner {
    fn spawn(
        &self,
        command: String,
        args: Vec<String>,
        cwd: Option<String>,
        env: Option<HashMap<String, String>>,
        extend_env: bool,
        shell: bool,
        _force_kill_after_ms: u64,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
        let mut process = if shell {
            shell_command(&command)
        } else {
            let mut process = Command::new(&command);
            process.args(&args);
            process
        };
        if let Some(cwd) = cwd {
            process.current_dir(cwd);
        }
        // Without its own variables the child inherits the server's.
        if env.is_some() && !extend_env {
            process.env_clear();
        }
        process.envs(&self.inherited);
        for name in &self.unset {
            process.env_remove(name);
        }
        process.envs(env.into_iter().flatten());
        process
            .stdin(if self.has_stdin {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            process.creation_flags(CREATE_NO_WINDOW);
        }
        Box::pin(async move {
            let mut child = process
                .spawn()
                .map_err(|error| json!({ "name": "Error", "message": error.to_string() }))?;
            let (stdin, stdout, stderr) =
                (child.stdin.take(), child.stdout.take(), child.stderr.take());
            let (kill, mut killed) = oneshot::channel::<()>();
            let (exited, exit) = oneshot::channel();
            tokio::spawn(async move {
                let status = tokio::select! {
                    status = child.wait() => status,
                    _ = &mut killed => {
                        // The process may have ended since; waiting still reaps it.
                        let _ = child.start_kill();
                        child.wait().await
                    }
                };
                let code = match status {
                    Ok(status) => status
                        .code()
                        .ok_or_else(|| "the process ended without an exit code".to_string()),
                    Err(error) => Err(error.to_string()),
                };
                // Nobody is left to tell once the handle is dropped.
                let _ = exited.send(code);
            });
            let exit: Exit = exit
                .map(|code| code.unwrap_or_else(|error| Err(error.to_string())))
                .boxed()
                .shared();
            Ok(Arc::new(Child {
                stdin: Mutex::new(stdin),
                stdout: Mutex::new(stdout),
                stderr: Mutex::new(stderr),
                exit,
                _kill: kill,
            }) as Arc<dyn ChildProcessHandle>)
        })
    }
}
