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

use crate::git::Running;
use crate::process::node_child_process_spawner::{check_working_directory, to_platform_error};
use crate::process_runner::{
    self, ChildProcessHandle, ChildProcessSpawner, ProcessRunError, ProcessRunInput,
};
use crate::server_source_control_host::{SourceControlProcessInput, SourceControlProcessOutput};
use crate::vcs_process::{
    self, DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_TIMEOUT, REPOSITORY_SELECTORS, SERVER_GIT_CONFIG,
    VCS_PROCESS_CONCURRENCY, git_config_env,
};

const OUTPUT_TRUNCATED_MARKER: &str = "\n\n[truncated]";
// Forge CLIs can take seconds per call; cap them together so git keeps slots.
const NON_GIT_PROCESS_CONCURRENCY: usize = VCS_PROCESS_CONCURRENCY / 2;

tokio::task_local! {
    static BACKGROUND: ();
}

/// `VcsProcess.Background`: the non-git calls of `work`, such as the pull request sync sweep's,
/// leave one slot for the rest. A task that `work` spawns does not inherit it.
pub async fn in_background<T>(work: impl Future<Output = T>) -> T {
    BACKGROUND.scope((), work).await
}

pub struct VcsProcess {
    platform: String,
    environment: HashMap<String, String>,
    pub(super) processes: Semaphore,
    pub(super) non_git: Semaphore,
    pub(super) background: Semaphore,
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

fn context(input: &SourceControlProcessInput, tag: &str) -> Value {
    vcs_process::error_context(
        tag,
        &input.operation,
        &input.command,
        &input.cwd,
        input.args.len(),
    )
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
    vcs_process::exit_error(
        context(input, "VcsProcessExitError"),
        code,
        stderr,
        truncated,
        classified,
        input.not_found_detail.as_deref(),
    )
}

impl VcsProcess {
    pub fn new(platform: &str, environment: HashMap<String, String>) -> Self {
        Self {
            platform: platform.to_string(),
            environment,
            processes: Semaphore::new(VCS_PROCESS_CONCURRENCY),
            non_git: Semaphore::new(NON_GIT_PROCESS_CONCURRENCY),
            background: Semaphore::new(NON_GIT_PROCESS_CONCURRENCY - 1),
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
        let ended = Arc::new(Mutex::new(None));
        let runner = process_runner::make(
            Arc::new(Spawner {
                inherited: inherited.clone(),
                unset: environment.unset,
                has_stdin: input.stdin.is_some(),
                ended: Arc::clone(&ended),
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
        let ran = runner
            .run(ProcessRunInput {
                command: input.command.clone(),
                args: input.args.clone(),
                cwd: Some(input.cwd.clone()),
                spawn_cwd: input.spawn_cwd.clone(),
                timeout: Some(input.timeout_ms.map_or_else(
                    || DEFAULT_TIMEOUT.as_millis().to_string(),
                    |timeout_ms| timeout_ms.to_string(),
                )),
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
            .await;
        // A program that was stopped, and what it started, is gone before the caller goes on: a
        // checkout's `git` would write after its lock was given back.
        let ending = take(&ended);
        if let Some(ending) = ending {
            let _ = ending.await;
        }
        let output = ran.map_err(|error| process_error(input, error))?;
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
        // Taken first, so a background call still waiting holds no permit another call needs.
        let _background = if input.command != "git" && BACKGROUND.try_with(|()| ()).is_ok() {
            self.background.acquire().await.ok()
        } else {
            None
        };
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
    /// Finishes once the program and its process group are over.
    ended: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

fn exit_of(status: std::io::Result<std::process::ExitStatus>) -> Result<i32, String> {
    match status {
        Ok(status) => status
            .code()
            .ok_or_else(|| "the process ended without an exit code".to_string()),
        Err(error) => Err(error.to_string()),
    }
}

type Exit = Shared<BoxFuture<'static, Result<i32, String>>>;

struct Child {
    stdin: Mutex<Option<ChildStdin>>,
    stdout: Mutex<Option<ChildStdout>>,
    stderr: Mutex<Option<ChildStderr>>,
    exit: Exit,
    /// Dropped with the handle, which ends the process and what it started.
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
        if let Some(cwd) = &cwd {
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
        #[cfg(unix)]
        process.process_group(0);
        let ended = Arc::clone(&self.ended);
        Box::pin(async move {
            check_working_directory(cwd.as_deref()).await?;
            // Only the program is named: its arguments, or the line of a shell, can hold a token.
            let mut child = process.spawn().map_err(|error| {
                let program = process.as_std().get_program().to_string_lossy();
                to_platform_error("spawn", &error, &program, &[])
            })?;
            let (stdin, stdout, stderr) =
                (child.stdin.take(), child.stdout.take(), child.stderr.take());
            let (kill, mut killed) = oneshot::channel::<()>();
            let (exited, exit) = oneshot::channel();
            let mut run = Running::leading(child);
            let ending = tokio::spawn(async move {
                let finished = tokio::select! {
                    status = run.wait() => Some(status),
                    _ = &mut killed => None,
                };
                match finished {
                    Some(status) => {
                        // Nobody is left to tell once the handle is dropped.
                        let _ = exited.send(exit_of(status));
                        // Its output may be held open by what it started.
                        let _ = killed.await;
                        run.end().await;
                    }
                    None => run.end().await,
                }
                // Windows ends a program's tree only from this drop, which blocks.
                let _ = tokio::task::spawn_blocking(move || drop(run)).await;
            });
            *ended.lock().unwrap_or_else(PoisonError::into_inner) = Some(ending);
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
