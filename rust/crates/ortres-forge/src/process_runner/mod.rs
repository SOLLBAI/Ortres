#![allow(dead_code)]
#![allow(
    clippy::enum_variant_names,
    clippy::result_large_err,
    clippy::too_many_arguments,
    clippy::type_complexity
)]

//! Process runner, ported from `apps/server/src/processRunner.ts` lines 1–409.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use futures::stream::{BoxStream, StreamExt};
use serde_json::Value;

#[path = "../../../ortres-provider/src/provider_core/server_collect_stream_text.rs"]
mod server_collect_stream_text;
use ortres_shared::shell;

use server_collect_stream_text::{CollectedUint8StreamText, decode_utf8};

pub const DEFAULT_TIMEOUT: &str = "60 seconds";
pub const FORCE_KILL_AFTER: &str = "1 second";
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone)]
pub struct ProcessRunInput {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub spawn_cwd: Option<String>,
    pub timeout: Option<String>,
    pub env: Option<HashMap<String, String>>,
    pub stdin: Option<String>,
    pub on_stdout_chunk: Option<Arc<dyn Fn(&[u8]) + Send + Sync>>,
    pub on_spawn: Option<Arc<dyn Fn() + Send + Sync>>,
    pub max_output_bytes: Option<usize>,
    pub output_mode: Option<String>,
    pub truncated_marker: Option<String>,
    pub timeout_behavior: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessRunOutput {
    pub stdout: String,
    pub stderr: String,
    pub code: Option<i32>,
    pub timed_out: bool,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub stdout_invalid_utf8: bool,
    pub stderr_invalid_utf8: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProcessInvocationFields {
    pub command: String,
    pub argument_count: usize,
    pub cwd: Option<String>,
    pub spawn_cwd: Option<String>,
}

fn format_invocation(command: &str, cwd: Option<&str>, spawn_cwd: Option<&str>) -> String {
    let execution_cwd = spawn_cwd.or(cwd);
    match execution_cwd {
        Some(execution_cwd) => format!("'{command}' in '{execution_cwd}'"),
        None => format!("'{command}'"),
    }
}

/// `formatProcessInvocation`.
pub fn format_process_invocation(input: &ProcessInvocationFields) -> String {
    format_invocation(
        &input.command,
        input.cwd.as_deref(),
        input.spawn_cwd.as_deref(),
    )
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProcessSpawnError {
    pub command: String,
    pub argument_count: usize,
    pub cwd: Option<String>,
    pub spawn_cwd: Option<String>,
    pub resolved_command: Option<String>,
    pub resolved_argument_count: Option<usize>,
    pub shell: Option<bool>,
    pub cause: Value,
}

impl ProcessSpawnError {
    pub fn message(&self) -> String {
        format!(
            "Failed to spawn process {}",
            format_invocation(
                &self.command,
                self.cwd.as_deref(),
                self.spawn_cwd.as_deref()
            )
        )
    }
}

impl fmt::Display for ProcessSpawnError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}
impl std::error::Error for ProcessSpawnError {}

#[derive(Debug, Clone, PartialEq)]
pub struct ProcessStdinError {
    pub command: String,
    pub argument_count: usize,
    pub cwd: Option<String>,
    pub spawn_cwd: Option<String>,
    pub stdin_bytes: usize,
    pub cause: Value,
}

impl ProcessStdinError {
    pub fn message(&self) -> String {
        format!(
            "Failed to write stdin for process {}",
            format_invocation(
                &self.command,
                self.cwd.as_deref(),
                self.spawn_cwd.as_deref()
            )
        )
    }
}

impl fmt::Display for ProcessStdinError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}
impl std::error::Error for ProcessStdinError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOutputLimitError {
    pub command: String,
    pub argument_count: usize,
    pub cwd: Option<String>,
    pub spawn_cwd: Option<String>,
    pub stream: String,
    pub max_bytes: usize,
    pub observed_bytes: usize,
}

impl ProcessOutputLimitError {
    pub fn message(&self) -> String {
        format!(
            "Process {} {} produced {} bytes, exceeding the {} byte limit",
            format_invocation(
                &self.command,
                self.cwd.as_deref(),
                self.spawn_cwd.as_deref()
            ),
            self.stream,
            self.observed_bytes,
            self.max_bytes
        )
    }
}

impl fmt::Display for ProcessOutputLimitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}
impl std::error::Error for ProcessOutputLimitError {}

#[derive(Debug, Clone, PartialEq)]
pub struct ProcessReadError {
    pub command: String,
    pub argument_count: usize,
    pub cwd: Option<String>,
    pub spawn_cwd: Option<String>,
    pub stream: String,
    pub cause: Value,
}

impl ProcessReadError {
    pub fn message(&self) -> String {
        format!(
            "Failed to read {} for process {}",
            self.stream,
            format_invocation(
                &self.command,
                self.cwd.as_deref(),
                self.spawn_cwd.as_deref()
            )
        )
    }
}

impl fmt::Display for ProcessReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}
impl std::error::Error for ProcessReadError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessTimeoutError {
    pub command: String,
    pub argument_count: usize,
    pub cwd: Option<String>,
    pub spawn_cwd: Option<String>,
    pub timeout_ms: u64,
}

impl ProcessTimeoutError {
    pub fn message(&self) -> String {
        format!(
            "Process {} timed out after {}ms",
            format_invocation(
                &self.command,
                self.cwd.as_deref(),
                self.spawn_cwd.as_deref()
            ),
            self.timeout_ms
        )
    }
}

impl fmt::Display for ProcessTimeoutError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}
impl std::error::Error for ProcessTimeoutError {}

/// `ProcessRunError`.
#[derive(Debug, Clone, PartialEq)]
pub enum ProcessRunError {
    ProcessSpawnError(ProcessSpawnError),
    ProcessStdinError(ProcessStdinError),
    ProcessOutputLimitError(ProcessOutputLimitError),
    ProcessReadError(ProcessReadError),
    ProcessTimeoutError(ProcessTimeoutError),
}

impl fmt::Display for ProcessRunError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProcessRunError::ProcessSpawnError(error) => error.fmt(formatter),
            ProcessRunError::ProcessStdinError(error) => error.fmt(formatter),
            ProcessRunError::ProcessOutputLimitError(error) => error.fmt(formatter),
            ProcessRunError::ProcessReadError(error) => error.fmt(formatter),
            ProcessRunError::ProcessTimeoutError(error) => error.fmt(formatter),
        }
    }
}
impl std::error::Error for ProcessRunError {}

/// `ChildProcessSpawner` service boundary, passed explicitly.
pub trait ChildProcessSpawner: Send + Sync {
    fn spawn(
        &self,
        command: String,
        args: Vec<String>,
        cwd: Option<String>,
        env: Option<HashMap<String, String>>,
        extend_env: bool,
        shell: bool,
        force_kill_after_ms: u64,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>>;
}

/// `ChildProcessHandle` methods the runner reads.
pub trait ChildProcessHandle: Send + Sync {
    fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>>;
    fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>>;
    fn write_stdin(&self, input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>>;
    fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>>;
    /// `None` when the spawner does not report it.
    fn pid(&self) -> Option<u32> {
        None
    }
    fn is_running(&self) -> bool {
        self.exit_code().now_or_never().is_none()
    }
}

/// `ProcessRunner`.
pub struct ProcessRunner {
    spawner: Arc<dyn ChildProcessSpawner>,
    platform: String,
    host_environment: HashMap<String, String>,
    resolve_spawn_executable:
        Option<Arc<dyn Fn(&str, &str, &HashMap<String, String>) -> Option<String> + Send + Sync>>,
}

/// `make`.
pub fn make(
    spawner: Arc<dyn ChildProcessSpawner>,
    platform: &str,
    host_environment: HashMap<String, String>,
    resolve_spawn_executable: Option<
        Arc<dyn Fn(&str, &str, &HashMap<String, String>) -> Option<String> + Send + Sync>,
    >,
) -> ProcessRunner {
    ProcessRunner {
        spawner,
        platform: platform.to_string(),
        host_environment,
        resolve_spawn_executable,
    }
}

/// `layer`.
pub fn layer(
    spawner: Arc<dyn ChildProcessSpawner>,
    platform: &str,
    host_environment: HashMap<String, String>,
    resolve_spawn_executable: Option<
        Arc<dyn Fn(&str, &str, &HashMap<String, String>) -> Option<String> + Send + Sync>,
    >,
) -> ProcessRunner {
    make(
        spawner,
        platform,
        host_environment,
        resolve_spawn_executable,
    )
}

fn parse_duration_ms(input: &str) -> u64 {
    let trimmed = input.trim();
    if let Ok(milliseconds) = trimmed.parse::<u64>() {
        return milliseconds;
    }
    let mut parts = trimmed.split_whitespace();
    let value = parts.next().and_then(|value| value.parse::<f64>().ok());
    let unit = parts.next().unwrap_or("ms").to_lowercase();
    let multiplier = match unit.as_str() {
        "ms" | "millisecond" | "milliseconds" => 1.0,
        "s" | "second" | "seconds" => 1_000.0,
        "m" | "minute" | "minutes" => 60_000.0,
        _ => 1.0,
    };
    match value {
        Some(value) if value.is_finite() && value >= 0.0 => (value * multiplier) as u64,
        _ => 60_000,
    }
}

fn command_name(command: &str) -> &str {
    command.rsplit(['\\', '/']).next().unwrap_or(command)
}

fn windows_extension(command: &str) -> String {
    let name = command_name(command);
    match name.rfind('.') {
        Some(index) => name[index..].to_lowercase(),
        None => String::new(),
    }
}

struct ResolvedSpawnCommand {
    command: String,
    args: Vec<String>,
    shell: bool,
}

fn resolve_spawn_command(runner: &ProcessRunner, input: &ProcessRunInput) -> ResolvedSpawnCommand {
    let is_macos_git = runner.platform == "darwin" && input.command == "git";
    if runner.platform != "win32" && !is_macos_git {
        return ResolvedSpawnCommand {
            command: input.command.clone(),
            args: input.args.clone(),
            shell: false,
        };
    }
    let mut env = runner.host_environment.clone();
    if let Some(input_env) = &input.env {
        env.extend(input_env.clone());
    }
    let resolved = match &runner.resolve_spawn_executable {
        Some(resolver) => resolver(&input.command, &runner.platform, &env),
        None => shell::resolve_spawn_executable_with_node(&input.command, &runner.platform, &env),
    };
    let resolved_command = resolved.unwrap_or_else(|| input.command.clone());
    if is_macos_git {
        return ResolvedSpawnCommand {
            command: resolved_command,
            args: input.args.clone(),
            shell: false,
        };
    }
    let extension = windows_extension(&resolved_command);
    if extension != ".cmd" && extension != ".bat" {
        return ResolvedSpawnCommand {
            command: resolved_command,
            args: input.args.clone(),
            shell: false,
        };
    }
    let mut parts = vec![resolved_command];
    parts.extend(input.args.iter().cloned());
    let command = parts
        .iter()
        .map(|part| shell::escape_windows_shell_arg(part))
        .collect::<Vec<_>>()
        .join(" ");
    ResolvedSpawnCommand {
        command,
        args: Vec::new(),
        shell: true,
    }
}

fn output_limit(
    invocation: &ProcessInvocationFields,
    stream_name: &str,
    max_bytes: usize,
    observed_bytes: usize,
) -> ProcessRunError {
    ProcessRunError::ProcessOutputLimitError(ProcessOutputLimitError {
        command: invocation.command.clone(),
        argument_count: invocation.argument_count,
        cwd: invocation.cwd.clone(),
        spawn_cwd: invocation.spawn_cwd.clone(),
        stream: stream_name.to_string(),
        max_bytes,
        observed_bytes,
    })
}

fn read_error(
    invocation: &ProcessInvocationFields,
    stream_name: &str,
    cause: Value,
) -> ProcessRunError {
    ProcessRunError::ProcessReadError(ProcessReadError {
        command: invocation.command.clone(),
        argument_count: invocation.argument_count,
        cwd: invocation.cwd.clone(),
        spawn_cwd: invocation.spawn_cwd.clone(),
        stream: stream_name.to_string(),
        cause,
    })
}

async fn collect_text(
    invocation: &ProcessInvocationFields,
    stream_name: &str,
    stream: BoxStream<'static, Result<Vec<u8>, Value>>,
    max_output_bytes: usize,
    output_mode: &str,
    truncated_marker: &str,
) -> Result<CollectedUint8StreamText, ProcessRunError> {
    let stream = stream;
    if output_mode == "truncate" {
        let mut chunks: Vec<Vec<u8>> = Vec::new();
        let mut bytes = 0usize;
        let mut truncated = false;
        let mut stream = stream;
        while let Some(item) = stream.next().await {
            let chunk = item.map_err(|cause| read_error(invocation, stream_name, cause))?;
            if truncated {
                continue;
            }
            let remaining_bytes = max_output_bytes.saturating_sub(bytes);
            if remaining_bytes == 0 {
                truncated = true;
                continue;
            }
            let original_len = chunk.len();
            let next_chunk = if original_len > remaining_bytes {
                chunk[..remaining_bytes].to_vec()
            } else {
                chunk
            };
            let chunk_len = next_chunk.len();
            let is_truncated = original_len > remaining_bytes;
            chunks.push(next_chunk);
            bytes += chunk_len;
            if is_truncated {
                truncated = true;
            }
        }
        let total_len: usize = chunks.iter().map(|chunk| chunk.len()).sum();
        let mut concat = Vec::with_capacity(total_len);
        for chunk in &chunks {
            concat.extend_from_slice(chunk);
        }
        let decoded = decode_utf8(&concat);
        let text = if truncated {
            format!("{}{}", decoded.text, truncated_marker)
        } else {
            decoded.text
        };
        return Ok(CollectedUint8StreamText {
            text,
            truncated,
            bytes,
            invalid_utf8: decoded.invalid_utf8,
        });
    }

    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let mut bytes = 0usize;
    let mut stream = stream;
    while let Some(item) = stream.next().await {
        let chunk = item.map_err(|cause| read_error(invocation, stream_name, cause))?;
        let remaining_bytes = max_output_bytes.saturating_sub(bytes);
        if chunk.len() > remaining_bytes {
            return Err(output_limit(
                invocation,
                stream_name,
                max_output_bytes,
                bytes + chunk.len(),
            ));
        }
        bytes += chunk.len();
        chunks.push(chunk);
    }
    let total_len: usize = chunks.iter().map(|chunk| chunk.len()).sum();
    let mut concat = Vec::with_capacity(total_len);
    for chunk in &chunks {
        concat.extend_from_slice(chunk);
    }
    let decoded = decode_utf8(&concat);
    Ok(CollectedUint8StreamText {
        text: decoded.text,
        truncated: false,
        bytes,
        invalid_utf8: decoded.invalid_utf8,
    })
}

async fn run_process_core(
    runner: &ProcessRunner,
    input: &ProcessRunInput,
) -> Result<ProcessRunOutput, ProcessRunError> {
    let max_output_bytes = input.max_output_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES);
    let output_mode = input
        .output_mode
        .clone()
        .unwrap_or_else(|| "error".to_string());
    let truncated_marker = input.truncated_marker.clone().unwrap_or_default();
    let extend_env = input.env.is_some();
    let spawn_command = resolve_spawn_command(runner, input);
    let invocation = ProcessInvocationFields {
        command: input.command.clone(),
        argument_count: input.args.len(),
        cwd: input.cwd.clone(),
        spawn_cwd: input.spawn_cwd.clone(),
    };

    let to_spawn_error = |cause: Value| {
        ProcessRunError::ProcessSpawnError(ProcessSpawnError {
            command: invocation.command.clone(),
            argument_count: invocation.argument_count,
            cwd: invocation.cwd.clone(),
            spawn_cwd: invocation.spawn_cwd.clone(),
            resolved_command: Some(spawn_command.command.clone()),
            resolved_argument_count: Some(spawn_command.args.len()),
            shell: Some(spawn_command.shell),
            cause,
        })
    };
    let child = runner
        .spawner
        .spawn(
            spawn_command.command.clone(),
            spawn_command.args.clone(),
            input.spawn_cwd.clone().or_else(|| input.cwd.clone()),
            input.env.clone(),
            extend_env,
            spawn_command.shell,
            parse_duration_ms(FORCE_KILL_AFTER),
        )
        .await
        .map_err(to_spawn_error)?;

    if let Some(on_spawn) = &input.on_spawn {
        on_spawn();
    }

    let stdin_bytes = input.stdin.as_ref().map(|stdin| stdin.as_bytes().to_vec());
    let write_stdin = {
        let child = Arc::clone(&child);
        let invocation = invocation.clone();
        let stdin_bytes = stdin_bytes.clone();
        async move {
            let Some(stdin_bytes) = stdin_bytes else {
                return Ok(());
            };
            let stdin_bytes_len = stdin_bytes.len();
            child.write_stdin(stdin_bytes).await.map_err(|cause| {
                ProcessRunError::ProcessStdinError(ProcessStdinError {
                    command: invocation.command.clone(),
                    argument_count: invocation.argument_count,
                    cwd: invocation.cwd.clone(),
                    spawn_cwd: invocation.spawn_cwd.clone(),
                    stdin_bytes: stdin_bytes_len,
                    cause,
                })
            })
        }
    };

    let stdout_stream = match &input.on_stdout_chunk {
        Some(callback) => {
            let callback = Arc::clone(callback);
            child
                .stdout()
                .map(move |item| {
                    if let Ok(chunk) = &item {
                        callback(chunk);
                    }
                    item
                })
                .boxed()
        }
        None => child.stdout(),
    };
    let stdout_future = collect_text(
        &invocation,
        "stdout",
        stdout_stream,
        max_output_bytes,
        &output_mode,
        &truncated_marker,
    );
    let stderr_future = collect_text(
        &invocation,
        "stderr",
        child.stderr(),
        max_output_bytes,
        &output_mode,
        &truncated_marker,
    );
    let (stdout, stderr, stdin_error) = {
        let mut io = async { tokio::try_join!(stdout_future, stderr_future) }.boxed();
        let mut stdin = write_stdin.boxed();
        enum First {
            Io(Result<(CollectedUint8StreamText, CollectedUint8StreamText), ProcessRunError>),
            Stdin(Result<(), ProcessRunError>),
        }
        let first = tokio::select! {
            result = io.as_mut() => First::Io(result),
            result = stdin.as_mut() => First::Stdin(result),
        };
        match first {
            First::Io(result) => {
                let (stdout, stderr) = result?;
                let stdin_error = stdin.as_mut().await.err();
                (stdout, stderr, stdin_error)
            }
            First::Stdin(result) => {
                let stdin_error = result.err();
                let (stdout, stderr) = io.as_mut().await?;
                (stdout, stderr, stdin_error)
            }
        }
    };

    let exit_code = child
        .exit_code()
        .await
        .map_err(|cause| read_error(&invocation, "exitCode", cause))?;

    if exit_code == 0
        && let Some(error) = stdin_error
    {
        return Err(error);
    }

    Ok(ProcessRunOutput {
        stdout: stdout.text,
        stderr: stderr.text,
        code: Some(exit_code),
        timed_out: false,
        stdout_truncated: stdout.truncated,
        stderr_truncated: stderr.truncated,
        stdout_invalid_utf8: stdout.invalid_utf8,
        stderr_invalid_utf8: stderr.invalid_utf8,
    })
}

async fn finalize_run_process(
    runner: &ProcessRunner,
    input: &ProcessRunInput,
) -> Result<ProcessRunOutput, ProcessRunError> {
    let timeout_text = input
        .timeout
        .clone()
        .unwrap_or_else(|| DEFAULT_TIMEOUT.to_string());
    let timeout_ms = parse_duration_ms(&timeout_text);
    let timeout_duration = Duration::from_millis(timeout_ms);
    let timeout_behavior = input
        .timeout_behavior
        .clone()
        .unwrap_or_else(|| "error".to_string());
    match tokio::time::timeout(timeout_duration, run_process_core(runner, input)).await {
        Ok(result) => result,
        Err(_) => {
            if timeout_behavior == "timedOutResult" {
                return Ok(ProcessRunOutput {
                    stdout: String::new(),
                    stderr: String::new(),
                    code: None,
                    timed_out: true,
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: false,
                    stderr_invalid_utf8: false,
                });
            }
            Err(ProcessRunError::ProcessTimeoutError(ProcessTimeoutError {
                command: input.command.clone(),
                argument_count: input.args.len(),
                cwd: input.cwd.clone(),
                spawn_cwd: input.spawn_cwd.clone(),
                timeout_ms,
            }))
        }
    }
}

impl ProcessRunner {
    pub async fn run(&self, input: ProcessRunInput) -> Result<ProcessRunOutput, ProcessRunError> {
        finalize_run_process(self, &input).await
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use futures::stream;
    use serde_json::json;

    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    struct SpawnCall {
        command: String,
        args: Vec<String>,
        env: Option<HashMap<String, String>>,
        extend_env: bool,
        shell: bool,
    }

    struct FakeHandle {
        stdout: Vec<Result<Vec<u8>, Value>>,
        stderr: Vec<Result<Vec<u8>, Value>>,
        exit_code: Result<i32, Value>,
        stdin: Arc<Mutex<Vec<u8>>>,
        wait_for_stdin: bool,
        pending: bool,
        pending_exit: bool,
    }

    impl ChildProcessHandle for FakeHandle {
        fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            if self.pending {
                return stream::pending().boxed();
            }
            stream::iter(self.stdout.clone()).boxed()
        }

        fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            if self.pending {
                return stream::pending().boxed();
            }
            stream::iter(self.stderr.clone()).boxed()
        }

        fn write_stdin(&self, input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
            let stdin = Arc::clone(&self.stdin);
            Box::pin(async move {
                stdin.lock().unwrap().extend(input);
                Ok(())
            })
        }

        fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
            let exit_code = self.exit_code.clone();
            let stdin = Arc::clone(&self.stdin);
            let wait_for_stdin = self.wait_for_stdin;
            let pending = self.pending_exit;
            Box::pin(async move {
                if pending {
                    std::future::pending::<()>().await;
                }
                if wait_for_stdin && stdin.lock().unwrap().is_empty() {
                    std::future::pending::<()>().await;
                }
                exit_code
            })
        }
    }

    struct FakeSpawner {
        calls: Arc<Mutex<Vec<SpawnCall>>>,
        handle: Option<Arc<FakeHandle>>,
        spawn_error: Option<Value>,
    }

    impl ChildProcessSpawner for FakeSpawner {
        fn spawn(
            &self,
            command: String,
            args: Vec<String>,
            _cwd: Option<String>,
            env: Option<HashMap<String, String>>,
            extend_env: bool,
            shell: bool,
            _force_kill_after_ms: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
            self.calls.lock().unwrap().push(SpawnCall {
                command,
                args,
                env,
                extend_env,
                shell,
            });
            let handle = self.handle.clone();
            let error = self.spawn_error.clone();
            Box::pin(async move {
                if let Some(error) = error {
                    return Err(error);
                }
                match handle {
                    Some(handle) => Ok(handle as Arc<dyn ChildProcessHandle>),
                    None => Err(Value::Null),
                }
            })
        }
    }

    fn handle_with(stdout: &[u8]) -> Arc<FakeHandle> {
        Arc::new(FakeHandle {
            stdout: vec![Ok(stdout.to_vec())],
            stderr: Vec::new(),
            exit_code: Ok(0),
            stdin: Arc::new(Mutex::new(Vec::new())),
            wait_for_stdin: false,
            pending: false,
            pending_exit: false,
        })
    }

    fn runner_with(
        platform: &str,
        handle: Option<Arc<FakeHandle>>,
        calls: Arc<Mutex<Vec<SpawnCall>>>,
        host_environment: HashMap<String, String>,
        resolve_spawn_executable: Option<
            Arc<dyn Fn(&str, &str, &HashMap<String, String>) -> Option<String> + Send + Sync>,
        >,
    ) -> ProcessRunner {
        make(
            Arc::new(FakeSpawner {
                calls,
                handle,
                spawn_error: None,
            }),
            platform,
            host_environment,
            resolve_spawn_executable,
        )
    }

    fn empty_input(command: &str, args: &[&str]) -> ProcessRunInput {
        ProcessRunInput {
            command: command.to_string(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            cwd: None,
            spawn_cwd: None,
            timeout: None,
            env: None,
            stdin: None,
            on_stdout_chunk: None,
            on_spawn: None,
            max_output_bytes: None,
            output_mode: None,
            truncated_marker: None,
            timeout_behavior: None,
        }
    }

    #[tokio::test]
    async fn resolves_and_escapes_windows_command_shims_before_spawning() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let handle = handle_with(b"[]");
        let calls_clone = Arc::clone(&calls);
        let runner = runner_with(
            "win32",
            Some(handle),
            Arc::clone(&calls),
            HashMap::from([
                (
                    "PATH".to_string(),
                    "C:\\Users\\tester\\AppData\\Roaming\\npm".to_string(),
                ),
                ("PATHEXT".to_string(), ".COM;.EXE;.BAT;.CMD".to_string()),
            ]),
            Some(Arc::new(move |_command, _platform, env| {
                let calls = Arc::clone(&calls_clone);
                if env.get("PATH").map(String::as_str)
                    == Some("C:\\Users\\tester\\AppData\\Roaming\\npm")
                    && env.get("AZURE_CONFIG_DIR").map(String::as_str)
                        == Some("C:\\Users\\tester\\.azure")
                {
                    Some("C:\\Users\\tester\\AppData\\Roaming\\npm\\az.cmd".to_string())
                } else {
                    let _ = calls;
                    None
                }
            })),
        );
        let mut input = empty_input(
            "az",
            &[
                "repos",
                "pr",
                "list",
                "--source-branch",
                "feature & release",
            ],
        );
        input.env = Some(HashMap::from([(
            "AZURE_CONFIG_DIR".to_string(),
            "C:\\Users\\tester\\.azure".to_string(),
        )]));
        let result = runner.run(input).await.expect("run");
        assert_eq!(result.stdout, "[]");
        let calls = calls.lock().unwrap();
        assert_eq!(
            calls[0].command,
            [
                "^\"C:\\Users\\tester\\AppData\\Roaming\\npm\\az.cmd^\"",
                "^\"repos^\"",
                "^\"pr^\"",
                "^\"list^\"",
                "^\"--source-branch^\"",
                "^\"feature^ ^&^ release^\"",
            ]
            .join(" ")
        );
        assert!(calls[0].args.is_empty());
        assert!(calls[0].shell);
        assert!(calls[0].extend_env);
    }

    #[tokio::test]
    async fn types_spawn_failures_that_the_platform_spawner_throws_synchronously() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let defect = json!({"message": "spawn jj ENOTDIR", "code": "ENOTDIR"});
        let runner = ProcessRunner {
            spawner: Arc::new(FakeSpawner {
                calls,
                handle: None,
                spawn_error: Some(defect.clone()),
            }),
            platform: "linux".to_string(),
            host_environment: HashMap::new(),
            resolve_spawn_executable: None,
        };
        let mut input = empty_input("jj", &["--version"]);
        input.cwd = Some("/repo".to_string());
        let error = runner.run(input).await.expect_err("spawn failure");
        match error {
            ProcessRunError::ProcessSpawnError(error) => {
                assert_eq!(error.command, "jj");
                assert_eq!(error.argument_count, 1);
                assert_eq!(error.cwd.as_deref(), Some("/repo"));
                assert_eq!(error.cause, defect);
            }
            _ => panic!("expected ProcessSpawnError"),
        }
    }

    #[tokio::test]
    async fn reports_child_startup_before_delivering_cancellation_during_acquisition() {
        let started = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(tokio::sync::Notify::new());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let pending_handle = Arc::new(FakeHandle {
            stdout: Vec::new(),
            stderr: Vec::new(),
            exit_code: Ok(0),
            stdin: Arc::new(Mutex::new(Vec::new())),
            wait_for_stdin: false,
            pending: true,
            pending_exit: true,
        });
        let runner = Arc::new(runner_with(
            "linux",
            Some(pending_handle),
            calls,
            HashMap::new(),
            None,
        ));
        let mut input = empty_input("git", &["restore"]);
        let started_flag = Arc::clone(&started);
        let notify_clone = Arc::clone(&notify);
        input.on_spawn = Some(Arc::new(move || {
            started_flag.store(true, Ordering::SeqCst);
            notify_clone.notify_one();
        }));
        let run_task = tokio::spawn(async move { runner.run(input).await });
        notify.notified().await;
        run_task.abort();
        let join_result = run_task.await;
        assert!(started.load(Ordering::SeqCst));
        assert!(join_result.expect_err("cancelled").is_cancelled());
    }

    #[tokio::test]
    async fn fails_when_output_exceeds_max_buffer_in_default_mode() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let runner = runner_with(
            "linux",
            Some(handle_with(&vec![b'x'; 2048])),
            calls,
            HashMap::new(),
            None,
        );
        let mut input = empty_input("fake", &["stdout-bytes", "2048"]);
        input.max_output_bytes = Some(128);
        let error = runner.run(input).await.expect_err("output limit");
        match error {
            ProcessRunError::ProcessOutputLimitError(error) => {
                assert_eq!(error.stream, "stdout");
                assert_eq!(error.max_bytes, 128);
                assert_eq!(error.observed_bytes, 2048);
                assert_eq!(
                    error.message(),
                    "Process 'fake' stdout produced 2048 bytes, exceeding the 128 byte limit"
                );
            }
            _ => panic!("expected ProcessOutputLimitError"),
        }
    }

    #[tokio::test]
    async fn accepts_output_at_the_byte_limit_followed_by_an_empty_chunk() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let handle = Arc::new(FakeHandle {
            stdout: vec![Ok(b"exactly".to_vec()), Ok(Vec::new())],
            stderr: Vec::new(),
            exit_code: Ok(0),
            stdin: Arc::new(Mutex::new(Vec::new())),
            wait_for_stdin: false,
            pending: false,
            pending_exit: false,
        });
        let runner = runner_with("linux", Some(handle), calls, HashMap::new(), None);
        let mut input = empty_input("fake", &["exact-limit"]);
        input.max_output_bytes = Some(b"exactly".len());
        let result = runner.run(input).await.expect("run");
        assert_eq!(result.stdout, "exactly");
    }

    #[tokio::test]
    async fn fails_fast_on_output_limit_before_timeout_for_long_running_output() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let chunk = vec![b'x'; 64];
        let handle = Arc::new(FakeHandle {
            stdout: (0..10).map(|_| Ok(chunk.clone())).collect(),
            stderr: Vec::new(),
            exit_code: Ok(0),
            stdin: Arc::new(Mutex::new(Vec::new())),
            wait_for_stdin: false,
            pending: false,
            pending_exit: true,
        });
        let runner = runner_with("linux", Some(handle), calls, HashMap::new(), None);
        let mut input = empty_input("fake", &["spam-stdout"]);
        input.max_output_bytes = Some(128);
        input.timeout = Some("2 seconds".to_string());
        let error = runner.run(input).await.expect_err("output limit");
        assert!(matches!(error, ProcessRunError::ProcessOutputLimitError(_)));
    }

    #[tokio::test]
    async fn truncates_output_when_output_mode_is_truncate() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let runner = runner_with(
            "linux",
            Some(handle_with(&vec![b'x'; 2048])),
            calls,
            HashMap::new(),
            None,
        );
        let mut input = empty_input("fake", &["stdout-bytes", "2048"]);
        input.max_output_bytes = Some(128);
        input.output_mode = Some("truncate".to_string());
        let result = runner.run(input).await.expect("run");
        assert_eq!(result.code, Some(0));
        assert!(result.stdout.len() <= 128);
        assert!(result.stdout_truncated);
        assert!(!result.stderr_truncated);
    }

    #[tokio::test]
    async fn writes_stdin_before_waiting_for_exit() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let stdin = Arc::new(Mutex::new(Vec::new()));
        let handle = Arc::new(FakeHandle {
            stdout: vec![Ok(b"stdin payload".to_vec())],
            stderr: Vec::new(),
            exit_code: Ok(0),
            stdin: Arc::clone(&stdin),
            wait_for_stdin: true,
            pending: false,
            pending_exit: false,
        });
        let runner = runner_with("linux", Some(handle), calls, HashMap::new(), None);
        let mut input = empty_input("fake", &["stdin-echo"]);
        input.stdin = Some("stdin payload".to_string());
        let result = tokio::time::timeout(Duration::from_secs(2), runner.run(input))
            .await
            .expect("did not hang")
            .expect("run");
        assert_eq!(result.stdout, "stdin payload");
        assert_eq!(result.code, Some(0));
        assert_eq!(*stdin.lock().unwrap(), b"stdin payload".to_vec());
    }
}
